//! The interactive Git workspace pane (`rex-explorer git-workspace`).
//!
//! Phase 2 shell: state, placeholder views, rendering, input, layer
//! self-management, and the sidebar control socket.

use std::collections::HashSet;
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use rex_explorer_core::git::branch::BranchSource;
use rex_explorer_core::git::commit::GitCommit;
use rex_explorer_core::git::compare::{
    BranchCompare, BranchComparePage, COMPARE_PAGE_SIZE, CompareTarget,
};
use rex_explorer_core::git::conflict;
use rex_explorer_core::git::diff::{DiffPair, DiffSide};
use rex_explorer_core::git::exec::CancelToken;
use rex_explorer_core::git::history::FileHistoryPage;
use rex_explorer_core::git::in_progress::detect as detect_in_progress;
use rex_explorer_core::git::patch::{LineRef, PatchOp, PatchSource};
use rex_explorer_core::git::reflog::{ReflogEntry, ReflogPage};
use rex_explorer_core::git::refs::RefKind;
use rex_explorer_core::git::repo::{Head, Oid, RepoPath, RepoStamp, RepositoryContext, discover};
use rex_explorer_core::git::sync::{self, PullStrategy};

pub mod branch_action;
pub mod conflict_action;
pub mod input;
pub mod layer;
pub mod open;
pub mod ops;
pub mod render;
pub mod reset_action;
pub mod socket;
pub mod stash_action;
pub mod state;
pub mod tag_action;

use state::{ChangesFilter, GitWorkspaceState, Side, ViewState};

/// How often the pane re-runs the bounded status query while visible and
/// showing a work-tree view (same interval as the sidebar's dirty marker).
const STATUS_REFRESH_INTERVAL: Duration = Duration::from_secs(5);
/// Reflog view page size.
pub const REFLOG_PAGE_SIZE: usize = 200;

fn view_needs_status(state: &GitWorkspaceState) -> bool {
    match &state.view {
        ViewState::Changes { .. } => true,
        ViewState::FileDiff { pair, .. } => GitWorkspaceState::side_for_pair(pair).is_some(),
        ViewState::Compare { target, .. } => matches!(target, CompareTarget::WorkTree),
        ViewState::Worktrees { .. } => true,
        ViewState::SessionChanges { .. } => true,
        _ => false,
    }
}

fn status_refresh_due(visible: bool, needs_status: bool, elapsed: Duration) -> bool {
    visible && needs_status && elapsed >= STATUS_REFRESH_INTERVAL
}

fn list_near_end(
    size: Option<(usize, usize)>,
    height_for_rows: impl FnOnce(usize) -> usize,
    scroll: usize,
    total: usize,
) -> bool {
    let (rows, _) = size.unwrap_or((24, 80));
    let list_height = height_for_rows(rows);
    total > 0 && scroll + list_height + 40 >= total
}

/// One shared predicate for floating layers (design §5.1): only
/// `kind == "floating"` layers can hold the workspace pane. Used by the
/// pane, the open path, and the sidebar's layer walk.
pub(crate) fn is_floating_layer(layer: &serde_json::Value) -> bool {
    layer.get("kind").and_then(|value| value.as_str()) == Some("floating")
}

/// The initial view requested by the command line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum OpenView {
    Changes,
    FileDiff,
    Graph,
    Reflog,
    Commit,
    Worktrees,
    Checkout,
    SessionChanges,
}

/// Which side of the changes a `--file` selection targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum OpenSide {
    Staged,
    Unstaged,
}

/// Action to start for a worktree selected by `--worktree`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum OpenWorktreeAction {
    Remove,
    New,
}

impl OpenWorktreeAction {
    pub fn as_str(self) -> &'static str {
        match self {
            OpenWorktreeAction::Remove => "remove",
            OpenWorktreeAction::New => "new",
        }
    }
}

/// Optional worktree selection/action passed to the workspace pane.
#[derive(Debug, Clone, Copy, Default)]
pub struct WorktreeOpen<'a> {
    pub path: Option<&'a Path>,
    pub action: Option<OpenWorktreeAction>,
}

/// Validate the worktree selection/action combination shared by the pane and
/// the open command.
pub(crate) fn validate_worktree_options(view: OpenView, worktree: WorktreeOpen<'_>) -> Result<()> {
    if worktree.action.is_some() && view != OpenView::Worktrees {
        bail!("--worktree-action requires --view worktrees");
    }
    match worktree.action {
        Some(OpenWorktreeAction::Remove) if worktree.path.is_none() => {
            bail!("--worktree-action remove requires --worktree");
        }
        Some(OpenWorktreeAction::New) if worktree.path.is_some() => {
            bail!("--worktree-action new does not take --worktree");
        }
        _ => {}
    }
    Ok(())
}

/// Full open options shared by `git-workspace` and `git-workspace-open`.
#[derive(Debug, Clone, Copy)]
pub struct OpenOptions<'a> {
    pub view: OpenView,
    pub sha: Option<&'a str>,
    pub file: Option<&'a str>,
    pub side: OpenSide,
    pub worktree: WorktreeOpen<'a>,
    pub branch: Option<&'a str>,
    pub block: Option<&'a str>,
}

impl OpenSide {
    pub fn as_str(self) -> &'static str {
        match self {
            OpenSide::Staged => "staged",
            OpenSide::Unstaged => "unstaged",
        }
    }
}

impl From<OpenSide> for Side {
    fn from(side: OpenSide) -> Self {
        match side {
            OpenSide::Staged => Side::Staged,
            OpenSide::Unstaged => Side::Unstaged,
        }
    }
}

fn initial_view(
    view: OpenView,
    sha: Option<&str>,
    file: Option<&str>,
    side: OpenSide,
    worktree: Option<&Path>,
    block: Option<&str>,
) -> Result<ViewState> {
    match view {
        OpenView::Changes => {
            let selected = match file {
                Some(path) => Some((side.into(), RepoPath::new(path)?)),
                None => None,
            };
            Ok(ViewState::Changes {
                filter: ChangesFilter::All,
                selected,
                scroll: 0,
            })
        }
        OpenView::FileDiff => {
            let path = file.ok_or_else(|| anyhow::anyhow!("--view file-diff requires --file"))?;
            Ok(ViewState::Changes {
                filter: ChangesFilter::All,
                selected: Some((side.into(), RepoPath::new(path)?)),
                scroll: 0,
            })
        }
        OpenView::Graph => Ok(ViewState::Graph {
            selected: sha.map(Oid::new).transpose()?,
            top: 0,
        }),
        OpenView::Reflog => Ok(ViewState::Reflog {
            ref_name: "HEAD".to_string(),
            selected: None,
            scroll: 0,
        }),
        OpenView::Commit => {
            let sha = sha.ok_or_else(|| anyhow::anyhow!("--view commit requires --sha"))?;
            let selected_file = file.map(RepoPath::new).transpose()?;
            Ok(ViewState::Commit {
                id: Oid::new(sha)?,
                selected_file,
                scroll: 0,
            })
        }
        OpenView::Worktrees => Ok(ViewState::Worktrees {
            selected: worktree.map(Path::to_path_buf),
            scroll: 0,
        }),
        OpenView::Checkout => {
            let sha = sha.ok_or_else(|| anyhow::anyhow!("--view checkout requires --sha"))?;
            Ok(ViewState::Commit {
                id: Oid::new(sha)?,
                selected_file: None,
                scroll: 0,
            })
        }
        OpenView::SessionChanges => {
            let block_id = block
                .map(str::trim)
                .filter(|block| !block.is_empty())
                .ok_or_else(|| anyhow::anyhow!("--view session-changes requires --block"))?;
            let _ = block_id;
            Ok(ViewState::SessionChanges {
                session_id: String::new(),
                agent: String::new(),
                live: false,
                base_oid: None,
                worktree_path: PathBuf::new(),
                selected: None,
                scroll: 0,
            })
        }
    }
}

fn view_for_target(target: &socket::NavigateTarget) -> ViewState {
    match target {
        socket::NavigateTarget::Changes { file, side } => ViewState::Changes {
            filter: ChangesFilter::All,
            selected: file.clone().map(|path| (*side, path)),
            scroll: 0,
        },
        socket::NavigateTarget::FileDiff { file, side } => ViewState::Changes {
            filter: ChangesFilter::All,
            selected: Some((*side, file.clone())),
            scroll: 0,
        },
        socket::NavigateTarget::Graph { selected } => ViewState::Graph {
            selected: selected.clone(),
            top: 0,
        },
        socket::NavigateTarget::Reflog { ref_name } => ViewState::Reflog {
            ref_name: ref_name.clone(),
            selected: None,
            scroll: 0,
        },
        socket::NavigateTarget::Commit { id } => ViewState::Commit {
            id: id.clone(),
            selected_file: None,
            scroll: 0,
        },
        socket::NavigateTarget::CheckoutBranch { oid: Some(id), .. } => ViewState::Commit {
            id: id.clone(),
            selected_file: None,
            scroll: 0,
        },
        socket::NavigateTarget::CheckoutBranch { oid: None, .. } => ViewState::Changes {
            filter: ChangesFilter::All,
            selected: None,
            scroll: 0,
        },
        socket::NavigateTarget::Worktrees { path, .. } => ViewState::Worktrees {
            selected: path.clone(),
            scroll: 0,
        },
        socket::NavigateTarget::Sync { .. } => ViewState::Changes {
            filter: ChangesFilter::All,
            selected: None,
            scroll: 0,
        },
        socket::NavigateTarget::AddIgnore { .. } => ViewState::Changes {
            filter: ChangesFilter::All,
            selected: None,
            scroll: 0,
        },
        socket::NavigateTarget::Branch { .. } => ViewState::Changes {
            filter: ChangesFilter::All,
            selected: None,
            scroll: 0,
        },
        socket::NavigateTarget::BranchCompare { base, target } => ViewState::BranchCompare {
            base: base.clone(),
            target: target.clone(),
            tab: state::CompareTab::MergeBase,
            selected_file: None,
            selected_commit: None,
            scroll: 0,
        },
        socket::NavigateTarget::Stash { index, sha, .. } => ViewState::Stash {
            index: *index,
            sha: sha.clone(),
            selected: None,
            scroll: 0,
        },
        socket::NavigateTarget::Tag { target, .. } => ViewState::Commit {
            id: target.clone(),
            selected_file: None,
            scroll: 0,
        },
        socket::NavigateTarget::SessionChanges { .. } => ViewState::SessionChanges {
            session_id: String::new(),
            agent: String::new(),
            live: false,
            base_oid: None,
            worktree_path: PathBuf::new(),
            selected: None,
            scroll: 0,
        },
    }
}

fn sync_state(block: Option<&str>, state: &GitWorkspaceState) {
    let Some(block) = block else {
        return;
    };
    if let Err(error) = socket::write_state(block, state) {
        eprintln!("git-workspace: cannot write state file: {error}");
    }
}

fn same_repo_path(left: &Path, right: &Path) -> bool {
    match (std::fs::canonicalize(left), std::fs::canonicalize(right)) {
        (Ok(left), Ok(right)) => left == right,
        _ => left == right,
    }
}

fn should_queue_navigate(
    dialog_open: bool,
    current_root: &Path,
    nav: &socket::NavigateRequest,
) -> bool {
    dialog_open && nav.repo.root != current_root
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PendingWorktreeAction {
    Remove(PathBuf),
    New,
}

fn apply_navigate(
    state: &mut GitWorkspaceState,
    nav: socket::NavigateRequest,
    last_stamp: &mut Option<RepoStamp>,
) -> Option<PendingWorktreeAction> {
    if matches!(
        nav.target,
        socket::NavigateTarget::Sync { .. } | socket::NavigateTarget::AddIgnore { .. }
    ) {
        if state.repo.root != nav.repo.root {
            state.switch_repo(nav.repo);
            *last_stamp = Some(RepoStamp::compute(&state.repo.root));
        }
        return None;
    }
    let pending_worktree = match &nav.target {
        socket::NavigateTarget::Worktrees {
            path: Some(path),
            action: Some(socket::WorktreeTargetAction::Remove),
        } => Some(PendingWorktreeAction::Remove(path.clone())),
        socket::NavigateTarget::Worktrees {
            path: None,
            action: Some(socket::WorktreeTargetAction::New),
        } => Some(PendingWorktreeAction::New),
        _ => None,
    };
    let pending = match &nav.target {
        socket::NavigateTarget::FileDiff { file, .. } => Some(file.clone()),
        _ => None,
    };
    let pending_checkout = match &nav.target {
        socket::NavigateTarget::CheckoutBranch { branch, .. } => Some(branch.clone()),
        _ => None,
    };
    let pending_branch_action = match &nav.target {
        socket::NavigateTarget::Branch { action } => Some(action.clone()),
        _ => None,
    };
    let pending_stash_action = match &nav.target {
        socket::NavigateTarget::Stash {
            index,
            sha,
            action: Some(action),
        } => Some(state::PendingStashAction {
            index: *index,
            sha: sha.clone(),
            action: *action,
        }),
        _ => None,
    };
    let pending_tag_action = match &nav.target {
        socket::NavigateTarget::Tag {
            name,
            target,
            action,
        } => Some(state::PendingTagAction {
            name: name.clone(),
            target: target.clone(),
            action: *action,
        }),
        _ => None,
    };
    let target_view = view_for_target(&nav.target);
    if let socket::NavigateTarget::SessionChanges { block_id } = &nav.target {
        state.pending_session_block = Some(block_id.clone());
    }
    if state.repo.root == nav.repo.root {
        state.navigate(target_view);
    } else {
        state.switch_repo(nav.repo);
        state.view = target_view;
        *last_stamp = Some(RepoStamp::compute(&state.repo.root));
    }
    if matches!(state.view, ViewState::Worktrees { .. }) {
        state.worktrees.generation = None;
    }
    if let ViewState::Reflog { ref_name, .. } = &state.view
        && state.reflog.ref_name.as_deref() != Some(ref_name.as_str())
    {
        state.reflog = state::ReflogState::default();
    }
    state.pending_file_diff = None;
    state.pending_checkout = pending_checkout;
    state.pending_branch_action = pending_branch_action;
    state.pending_stash_action = pending_stash_action;
    state.pending_tag_action = pending_tag_action;
    if let Some(path) = pending {
        let generation = state.bump_generation();
        state.pending_file_diff = Some(state::PendingFileDiff { path, generation });
        state.resolve_pending_file_diff(Instant::now());
    }
    if matches!(state.view, ViewState::Graph { selected: None, .. }) {
        state.resolve_graph_selection();
    }
    if let ViewState::Commit { id, .. } = &state.view {
        let target_id = id.clone();
        if state
            .commit
            .detail
            .as_ref()
            .is_none_or(|detail| detail.commit.id != target_id)
        {
            state.commit = state::CommitViewState::default();
            state.commit.loading = true;
        }
    }
    pending_worktree
}

/// Apply a navigation request and update the pending worktree action. Only a
/// Worktrees navigate with the Remove or New action sets it; any other
/// navigation clears it so navigating away and back never confirms.
fn apply_navigate_with_pending_worktree(
    state: &mut GitWorkspaceState,
    nav: socket::NavigateRequest,
    last_stamp: &mut Option<RepoStamp>,
    pending_worktree: &mut Option<PendingWorktreeAction>,
) {
    *pending_worktree = apply_navigate(state, nav, last_stamp);
}

/// Clear a pending worktree action once the pane leaves the Worktrees view.
fn clear_pending_worktree_outside_worktrees(
    state: &GitWorkspaceState,
    pending_worktree: &mut Option<PendingWorktreeAction>,
) {
    if !matches!(state.view, ViewState::Worktrees { .. }) {
        *pending_worktree = None;
    }
}

/// Removes the pane's socket and state file on every exit path, including
/// paint errors after SIGHUP/EIO.
struct RuntimeFilesGuard {
    block: Option<String>,
}

impl RuntimeFilesGuard {
    fn new(block: Option<&str>) -> Self {
        Self {
            block: block.map(str::to_string),
        }
    }
}

impl Drop for RuntimeFilesGuard {
    fn drop(&mut self) {
        if let Some(block) = &self.block {
            let _ = std::fs::remove_file(socket::state_path(block));
            let _ = std::fs::remove_file(socket::socket_path(block));
        }
    }
}

fn paint(
    out: &mut impl Write,
    state: &GitWorkspaceState,
    sync: bool,
    theme: crate::appearance::Theme,
) -> std::io::Result<()> {
    let (rows, cols) = crate::viewer::terminal_size().unwrap_or((24, 80));
    let frame = render::render_frame_with_palette(
        state,
        cols,
        rows,
        crate::git_palette::Palette::detect(true).with_theme(theme),
    );
    crate::render::begin_synchronized(out, sync)?;
    out.write_all(frame.as_bytes())?;
    crate::render::end_synchronized(out, sync)
}

static RESIZED: AtomicBool = AtomicBool::new(false);
static TERMINATE: AtomicBool = AtomicBool::new(false);

extern "C" fn on_resize(_: libc::c_int) {
    RESIZED.store(true, Ordering::Relaxed);
}

extern "C" fn on_terminate(_: libc::c_int) {
    TERMINATE.store(true, Ordering::Relaxed);
}

fn submit_resize(
    rex: Arc<dyn layer::RexLayer>,
    session: String,
    layer_id: String,
    bounds: layer::Bounds,
    tx: std::sync::mpsc::Sender<layer::LayerEvent>,
) {
    std::thread::spawn(move || {
        let result = rex
            .resize_layer(&session, &layer_id, bounds)
            .map_err(|error| error.to_string());
        let _ = tx.send(layer::LayerEvent::ResizeFinished(result));
    });
}

/// Split inputs buffered while a landed layer move drains the tty: motion
/// belongs to the old coordinate frame and is discarded, a release or
/// focus-out ends the drag, and every other input stays queued in arrival
/// order for the main loop to handle once the reader resumes.
fn drain_resize_inputs(
    rx: &std::sync::mpsc::Receiver<crate::mouse::PanelInput>,
    queued: &mut std::collections::VecDeque<crate::mouse::PanelInput>,
) -> (usize, Option<&'static str>) {
    let mut drained = 0usize;
    let mut end_reason = None;
    while let Ok(input) = rx.try_recv() {
        match input {
            crate::mouse::PanelInput::Drag(_) | crate::mouse::PanelInput::Hover(_) => {
                drained += 1;
            }
            crate::mouse::PanelInput::Release => end_reason = Some("release"),
            crate::mouse::PanelInput::Focus(false) => {
                end_reason.get_or_insert("focus-out");
            }
            other => queued.push_back(other),
        }
    }
    (drained, end_reason)
}

/// Take the next input, draining inputs queued by a resize before waiting on
/// the reader channel again.
fn next_input(
    queued: &mut std::collections::VecDeque<crate::mouse::PanelInput>,
    rx: &std::sync::mpsc::Receiver<crate::mouse::PanelInput>,
    timeout: Duration,
) -> std::result::Result<crate::mouse::PanelInput, std::sync::mpsc::RecvTimeoutError> {
    if let Some(input) = queued.pop_front() {
        return Ok(input);
    }
    rx.recv_timeout(timeout)
}

fn apply_changes_result(
    state: &mut GitWorkspaceState,
    generation: u64,
    repo_root: &Path,
    result: Result<ops::ChangesData, String>,
) -> bool {
    if generation != state.generation || repo_root != state.repo.root {
        return false;
    }
    state.changes.loading = false;
    match result {
        Ok(data) => {
            state.changes.status = Some(data.status);
            state.changes.head_oid = data.head_oid;
            state.changes.conflicts = data.conflicts;
            state.changes.side_labels = data.side_labels;
            state.changes.submodules = data.submodules;
            state.changes.error = None;
            state.changes.loaded_generation = Some(generation);
        }
        Err(error) => state.changes.error = Some(error),
    }
    let selected_gone = match &state.view {
        ViewState::Changes {
            selected: Some((_, path)),
            ..
        } => {
            state.selected_change().is_none()
                && state
                    .pending_file_diff
                    .as_ref()
                    .is_none_or(|pending| &pending.path != path)
        }
        _ => false,
    };
    if selected_gone && let ViewState::Changes { selected, .. } = &mut state.view {
        *selected = None;
    }
    true
}

fn append_branch_compare_lists(
    existing: &mut BranchCompare,
    target_only: Vec<GitCommit>,
    base_only: Vec<GitCommit>,
    target_only_has_more: bool,
    base_only_has_more: bool,
) {
    let mut target_ids: HashSet<Oid> = existing
        .target_only
        .iter()
        .map(|commit| commit.id.clone())
        .collect();
    for commit in target_only {
        if target_ids.insert(commit.id.clone()) {
            existing.target_only.push(commit);
        }
    }
    let mut base_ids: HashSet<Oid> = existing
        .base_only
        .iter()
        .map(|commit| commit.id.clone())
        .collect();
    for commit in base_only {
        if base_ids.insert(commit.id.clone()) {
            existing.base_only.push(commit);
        }
    }
    existing.target_only_has_more = target_only_has_more;
    existing.base_only_has_more = base_only_has_more;
}

fn apply_branch_compare_result(
    state: &mut GitWorkspaceState,
    generation: u64,
    repo_root: &Path,
    base: &str,
    target: &str,
    page: usize,
    result: Result<BranchCompare, String>,
) -> bool {
    if generation != state.generation || repo_root != state.repo.root {
        return false;
    }
    if page > 0 {
        state.branch_compare.loading_more = false;
    }
    if !matches!(&state.view, ViewState::BranchCompare { base: view_base, target: view_target, .. }
        if view_base == base && view_target == target)
    {
        return false;
    }
    match result {
        Ok(data) => {
            if page == 0 {
                let no_merge_base = data.merge_base.is_none();
                state.branch_compare.data = Some(data);
                state.branch_compare.generation = Some(generation);
                state.branch_compare.loading = false;
                state.branch_compare.loading_more = false;
                state.branch_compare.error = None;
                state.branch_compare.page = 1;
                state.branch_compare.preview = state::DiffPreview::default();
                if no_merge_base
                    && let ViewState::BranchCompare { tab, .. } = &mut state.view
                    && *tab == state::CompareTab::MergeBase
                {
                    *tab = state::CompareTab::Direct;
                }
                state.resolve_branch_compare_selection();
                let (rows, _) = crate::viewer::terminal_size().unwrap_or((24, 80));
                let height = render::branch_compare_list_height(rows);
                if matches!(
                    &state.view,
                    ViewState::BranchCompare {
                        tab: state::CompareTab::Commits,
                        ..
                    }
                ) {
                    state.reveal_selected_branch_compare_commit(height);
                } else {
                    state.reveal_selected_branch_compare_file(height);
                }
            } else if let Some(existing) = &mut state.branch_compare.data {
                append_branch_compare_lists(
                    existing,
                    data.target_only,
                    data.base_only,
                    data.target_only_has_more,
                    data.base_only_has_more,
                );
                state.branch_compare.page = page + 1;
                state.branch_compare.loading_more = false;
                state.branch_compare.error = None;
            }
        }
        Err(error) => {
            if page == 0 {
                state.branch_compare.loading = false;
                state.branch_compare.generation = Some(generation);
            } else {
                state.branch_compare.loading_more = false;
            }
            state.branch_compare.error = Some(error);
        }
    }
    true
}

fn apply_branch_compare_page_result(
    state: &mut GitWorkspaceState,
    generation: u64,
    repo_root: &Path,
    base: &str,
    target: &str,
    page: usize,
    result: Result<BranchComparePage, String>,
) -> bool {
    if generation != state.generation || repo_root != state.repo.root {
        return false;
    }
    if page > 0 {
        state.branch_compare.loading_more = false;
    }
    if !matches!(&state.view, ViewState::BranchCompare { base: view_base, target: view_target, .. }
        if view_base == base && view_target == target)
    {
        return false;
    }
    match result {
        Ok(page_data) => {
            if let Some(existing) = &mut state.branch_compare.data {
                append_branch_compare_lists(
                    existing,
                    page_data.target_only,
                    page_data.base_only,
                    page_data.target_only_has_more,
                    page_data.base_only_has_more,
                );
                state.branch_compare.page = page + 1;
                state.branch_compare.error = None;
            }
        }
        Err(error) => {
            state.branch_compare.error = Some(error);
        }
    }
    true
}

fn drive_blame_query(
    state: &mut GitWorkspaceState,
    reader: &ops::GitReader,
    submitted_blame: &mut Option<(u64, Option<Oid>, RepoPath)>,
    blame_cancel: &mut Option<CancelToken>,
) -> bool {
    let ViewState::Blame { path, rev, .. } = &state.view else {
        if let Some(token) = blame_cancel.take() {
            token.cancel();
            *submitted_blame = None;
            state.blame = state::BlameState::default();
        }
        return false;
    };
    let path = path.clone();
    let rev = rev.clone();
    let mut redraw = false;
    let key = (state.generation, rev.clone(), path.clone());
    let in_flight = submitted_blame.as_ref() == Some(&key);
    let key_mismatch = state.blame.path.as_ref() != Some(&path) || state.blame.rev != rev;
    let stale_worktree = rev.is_none()
        && state
            .blame
            .generation
            .is_some_and(|generation| generation != state.generation);
    if key_mismatch || stale_worktree {
        if !in_flight {
            if let Some(token) = blame_cancel.take() {
                token.cancel();
            }
            *submitted_blame = None;
        }
        let cache_key = (state.repo.root.clone(), rev.clone(), path.clone());
        let cached = state
            .blame_cache
            .get(&cache_key)
            .and_then(|(cached_generation, data)| {
                (rev.is_some() || *cached_generation == state.generation).then(|| data.clone())
            });
        if let Some(data) = cached {
            state.blame = state::BlameState {
                path: Some(path.clone()),
                rev: rev.clone(),
                data: Some(data),
                loading: false,
                error: None,
                generation: Some(state.generation),
            };
            state.resolve_blame_selection();
            let (rows, _) = crate::viewer::terminal_size().unwrap_or((24, 80));
            state.reveal_selected_blame(render::blame_list_height(rows));
        } else {
            state.blame = state::BlameState {
                path: Some(path.clone()),
                rev: rev.clone(),
                loading: true,
                ..Default::default()
            };
        }
        redraw = true;
    }
    if state.blame.loading && submitted_blame.as_ref() != Some(&key) {
        if let Some(token) = blame_cancel.take() {
            token.cancel();
        }
        let cancel = CancelToken::new();
        if reader.submit(ops::ReadJob::Blame {
            generation: state.generation,
            repo: state.repo.clone(),
            path: path.clone(),
            rev: rev.clone(),
            cancel: cancel.clone(),
        }) {
            *submitted_blame = Some(key);
            *blame_cancel = Some(cancel);
        }
    }
    redraw
}

fn apply_file_history_result(
    state: &mut GitWorkspaceState,
    generation: u64,
    repo_root: &Path,
    path: &RepoPath,
    page: usize,
    result: Result<FileHistoryPage, String>,
) -> bool {
    if generation != state.generation || repo_root != state.repo.root {
        return false;
    }
    if page > 0 {
        state.history.loading_more = false;
    }
    if !matches!(&state.view, ViewState::History { path: view_path, .. } if view_path == path) {
        return false;
    }
    match result {
        Ok(page_data) => {
            let has_more = page_data.has_more;
            if page == 0 {
                state.history.entries = page_data.entries;
                state.history.page = 1;
                state.history.generation = Some(generation);
                state.history.error = None;
                state.history.loading = false;
                state.history.loading_more = false;
                state.history.path = Some(path.clone());
                state.history.preview = state::DiffPreview::default();
                state.resolve_history_selection();
                let (rows, _) = crate::viewer::terminal_size().unwrap_or((24, 80));
                state.reveal_selected_history(render::history_list_height(rows));
            } else {
                state.history.entries.extend(page_data.entries);
                state.history.page = page + 1;
                state.history.loading_more = false;
                state.history.error = None;
            }
            state.history.has_more = has_more;
        }
        Err(error) => {
            if page == 0 {
                state.history.loading = false;
                state.history.generation = Some(generation);
            } else {
                state.history.loading_more = false;
            }
            state.history.error = Some(error);
        }
    }
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DiffOwner {
    ChangesPreview,
    FileDiff,
    CommitPreview,
    ComparePreview,
    HistoryPreview,
    BranchComparePreview,
    StashPreview,
}

fn merge_patch_state(
    next: Option<crate::diff::PatchView>,
    previous: Option<crate::diff::PatchView>,
) -> Option<crate::diff::PatchView> {
    let mut next = next?;
    if let Some(prev) = previous {
        let keep_hunk = prev.keep_hunk.or(prev.cursor.map(|line| line.hunk));
        next.selected.clear();
        next.anchor = None;
        next.keep_hunk = None;
        next.cursor = None;
        next.default_cursor();
        if let Some(hunk) = keep_hunk
            && next.has_hunks()
        {
            next.set_cursor_hunk(hunk);
        }
    } else {
        next.default_cursor();
    }
    Some(next)
}

fn apply_diff_result(
    state: &mut GitWorkspaceState,
    generation: u64,
    repo_root: &Path,
    pair: &DiffPair,
    path: &RepoPath,
    owner: DiffOwner,
    result: Result<crate::diff::DiffLoad, String>,
) -> bool {
    let allowed_root = repo_root == state.repo.root
        || (owner == DiffOwner::FileDiff
            && state.session.worktree_path.as_deref() == Some(repo_root));
    if generation != state.generation || !allowed_root {
        return false;
    }
    match owner {
        DiffOwner::FileDiff => {
            let matches_view = matches!(
                &state.view,
                ViewState::FileDiff { pair: view_pair, path: view_path, .. }
                    if view_pair == pair && view_path == path
            );
            if !matches_view {
                return false;
            }
            state.file_diff.loading = false;
            state.file_diff.pair = Some(pair.clone());
            state.file_diff.path = Some(path.clone());
            match result {
                Ok(load) => {
                    let previous = state.file_diff.patch.take();
                    state.file_diff.file = load.file;
                    state.file_diff.patch = merge_patch_state(load.patch, previous);
                    state.file_diff.error = None;
                }
                Err(error) => state.file_diff.error = Some(error),
            }
        }
        DiffOwner::ChangesPreview => {
            let matches_selection = state
                .selected_change()
                .is_some_and(|row| row.path == *path && state.pair_for(row.side) == *pair);
            if !matches_selection {
                return false;
            }
            state.changes.preview.loading = false;
            state.changes.preview.side = GitWorkspaceState::side_for_pair(pair);
            state.changes.preview.path = Some(path.clone());
            match result {
                Ok(load) => {
                    state.changes.preview.file = load.file;
                    state.changes.preview.patch = load.patch;
                    state.changes.preview.error = None;
                }
                Err(error) => state.changes.preview.error = Some(error),
            }
        }
        DiffOwner::CommitPreview => {
            let matches_commit =
                state
                    .commit_diff_pair()
                    .is_some_and(|(current_pair, current_path, _)| {
                        current_pair == *pair && current_path == *path
                    });
            if !matches_commit {
                return false;
            }
            state.commit.preview.loading = false;
            state.commit.preview.side = None;
            state.commit.preview.path = Some(path.clone());
            match result {
                Ok(load) => {
                    state.commit.preview.file = load.file;
                    state.commit.preview.error = None;
                }
                Err(error) => state.commit.preview.error = Some(error),
            }
        }
        DiffOwner::ComparePreview => {
            let matches_compare =
                state
                    .compare_diff_target()
                    .is_some_and(|(current_pair, current_path, _)| {
                        current_pair == *pair && current_path == *path
                    });
            if !matches_compare {
                return false;
            }
            state.compare.preview.loading = false;
            state.compare.preview.side = None;
            state.compare.preview.path = Some(path.clone());
            match result {
                Ok(load) => {
                    state.compare.preview.file = load.file;
                    state.compare.preview.error = None;
                }
                Err(error) => state.compare.preview.error = Some(error),
            }
        }
        DiffOwner::HistoryPreview => {
            let matches_history =
                state
                    .history_diff_target()
                    .is_some_and(|(current_pair, current_path, _)| {
                        current_pair == *pair && current_path == *path
                    });
            if !matches_history {
                return false;
            }
            state.history.preview.loading = false;
            state.history.preview.side = None;
            state.history.preview.path = Some(path.clone());
            match result {
                Ok(load) => {
                    state.history.preview.file = load.file;
                    state.history.preview.error = None;
                }
                Err(error) => state.history.preview.error = Some(error),
            }
        }
        DiffOwner::BranchComparePreview => {
            let matches_compare = state.branch_compare_diff_target().is_some_and(
                |(current_pair, current_path, _)| current_pair == *pair && current_path == *path,
            );
            if !matches_compare {
                return false;
            }
            state.branch_compare.preview.loading = false;
            state.branch_compare.preview.side = None;
            state.branch_compare.preview.path = Some(path.clone());
            match result {
                Ok(load) => {
                    state.branch_compare.preview.file = load.file;
                    state.branch_compare.preview.error = None;
                }
                Err(error) => state.branch_compare.preview.error = Some(error),
            }
        }
        DiffOwner::StashPreview => {
            let matches_stash =
                state
                    .stash_diff_target()
                    .is_some_and(|(current_pair, current_path, _)| {
                        current_pair == *pair && current_path == *path
                    });
            if !matches_stash {
                return false;
            }
            state.stash.preview.loading = false;
            state.stash.preview.side = None;
            state.stash.preview.path = Some(path.clone());
            match result {
                Ok(load) => {
                    state.stash.preview.file = load.file;
                    state.stash.preview.error = None;
                }
                Err(error) => state.stash.preview.error = Some(error),
            }
        }
    }
    true
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct DiffKey {
    generation: u64,
    pair: DiffPair,
    path: RepoPath,
    old_path: Option<RepoPath>,
    side: Option<state::ChangesSide>,
    context: Option<usize>,
    owner: DiffOwner,
}

fn changes_view_needs_query(state: &GitWorkspaceState) -> bool {
    matches!(
        state.view,
        ViewState::Changes { .. } | ViewState::FileDiff { .. }
    )
}

/// The diff the current view needs, if any: the Changes preview or the
/// File Diff view.
fn current_diff_target(state: &GitWorkspaceState) -> Option<(DiffKey, ops::ReadJob)> {
    match &state.view {
        ViewState::Changes { .. } => {
            let row = state.selected_change()?;
            if row.submodule {
                return None;
            }
            let pair = state.pair_for(row.side);
            let side = Some(row.side);
            let key = DiffKey {
                generation: state.generation,
                pair: pair.clone(),
                path: row.path.clone(),
                old_path: row.old_path.clone(),
                side,
                context: Some(3),
                owner: DiffOwner::ChangesPreview,
            };
            let job = ops::ReadJob::Diff {
                generation: state.generation,
                repo: state.repo.clone(),
                pair,
                path: row.path,
                old_path: row.old_path,
                side,
                context: Some(3),
            };
            Some((key, job))
        }
        ViewState::FileDiff { pair, path, .. } => {
            let old_path = state
                .changes
                .status
                .as_ref()
                .and_then(|status| {
                    status
                        .staged
                        .iter()
                        .chain(status.unstaged.iter())
                        .find(|change| change.path == *path)
                        .and_then(|change| change.old_path.clone())
                })
                .or_else(|| state.revision_old_path(pair, path));
            let side = state.file_diff_target().map(|(side, _)| side);
            let key = DiffKey {
                generation: state.generation,
                pair: pair.clone(),
                path: path.clone(),
                old_path: old_path.clone(),
                side,
                context: Some(3),
                owner: DiffOwner::FileDiff,
            };
            let repo = if pair.new == DiffSide::WorkTree
                && state.session.pair.as_ref() == Some(pair)
                && let Some(session_root) = &state.session.worktree_path
            {
                RepositoryContext {
                    root: session_root.clone(),
                    git_dir: session_root.join(".git"),
                    head: state.repo.head.clone(),
                    upstream: None,
                }
            } else {
                state.repo.clone()
            };
            let job = ops::ReadJob::Diff {
                generation: state.generation,
                repo,
                pair: pair.clone(),
                path: path.clone(),
                old_path,
                side,
                context: Some(3),
            };
            Some((key, job))
        }
        ViewState::Commit { .. } => {
            let (pair, path, old_path) = state.commit_diff_pair()?;
            let key = DiffKey {
                generation: state.generation,
                pair: pair.clone(),
                path: path.clone(),
                old_path: old_path.clone(),
                side: None,
                context: Some(3),
                owner: DiffOwner::CommitPreview,
            };
            let job = ops::ReadJob::Diff {
                generation: state.generation,
                repo: state.repo.clone(),
                pair,
                path,
                old_path,
                side: None,
                context: Some(3),
            };
            Some((key, job))
        }
        ViewState::Compare { .. } => {
            let (pair, path, old_path) = state.compare_diff_target()?;
            let key = DiffKey {
                generation: state.generation,
                pair: pair.clone(),
                path: path.clone(),
                old_path: old_path.clone(),
                side: None,
                context: Some(3),
                owner: DiffOwner::ComparePreview,
            };
            let job = ops::ReadJob::Diff {
                generation: state.generation,
                repo: state.repo.clone(),
                pair,
                path,
                old_path,
                side: None,
                context: Some(3),
            };
            Some((key, job))
        }
        ViewState::History { .. } => {
            let (pair, path, old_path) = state.history_diff_target()?;
            let key = DiffKey {
                generation: state.generation,
                pair: pair.clone(),
                path: path.clone(),
                old_path: old_path.clone(),
                side: None,
                context: Some(3),
                owner: DiffOwner::HistoryPreview,
            };
            let job = ops::ReadJob::Diff {
                generation: state.generation,
                repo: state.repo.clone(),
                pair,
                path,
                old_path,
                side: None,
                context: Some(3),
            };
            Some((key, job))
        }
        ViewState::BranchCompare { .. } => {
            let (pair, path, old_path) = state.branch_compare_diff_target()?;
            let key = DiffKey {
                generation: state.generation,
                pair: pair.clone(),
                path: path.clone(),
                old_path: old_path.clone(),
                side: None,
                context: Some(3),
                owner: DiffOwner::BranchComparePreview,
            };
            let job = ops::ReadJob::Diff {
                generation: state.generation,
                repo: state.repo.clone(),
                pair,
                path,
                old_path,
                side: None,
                context: Some(3),
            };
            Some((key, job))
        }
        ViewState::Stash { .. } => {
            let (pair, path, old_path) = state.stash_diff_target()?;
            let key = DiffKey {
                generation: state.generation,
                pair: pair.clone(),
                path: path.clone(),
                old_path: old_path.clone(),
                side: None,
                context: Some(3),
                owner: DiffOwner::StashPreview,
            };
            let job = ops::ReadJob::Diff {
                generation: state.generation,
                repo: state.repo.clone(),
                pair,
                path,
                old_path,
                side: None,
                context: Some(3),
            };
            Some((key, job))
        }
        _ => None,
    }
}

/// Whether `key` requests a different File Diff file than `previous` (a new
/// generation for the same file does not count).
fn diff_target_changed(previous: Option<&DiffKey>, key: &DiffKey) -> bool {
    !previous.is_some_and(|old| {
        old.owner == DiffOwner::FileDiff
            && old.pair == key.pair
            && old.path == key.path
            && old.old_path == key.old_path
            && old.side == key.side
    })
}

/// Mark a new diff request as loading. Switching to another file clears the
/// previous File Diff content so it never renders under the new path.
fn begin_diff_request(state: &mut GitWorkspaceState, previous: Option<&DiffKey>, key: &DiffKey) {
    match key.owner {
        DiffOwner::FileDiff => {
            if diff_target_changed(previous, key) {
                state.file_diff.file = None;
                state.file_diff.patch = None;
                state.file_diff.pair = None;
                state.file_diff.path = None;
                state.file_diff.old_path = None;
            }
            state.file_diff.loading = true;
            state.file_diff.error = None;
        }
        DiffOwner::ChangesPreview => {
            state.changes.preview.loading = true;
            state.changes.preview.error = None;
            state.changes.preview.file = None;
            state.changes.preview.patch = None;
        }
        DiffOwner::CommitPreview => {
            state.commit.preview.loading = true;
            state.commit.preview.error = None;
            state.commit.preview.file = None;
            state.commit.preview.path = None;
        }
        DiffOwner::ComparePreview => {
            state.compare.preview.loading = true;
            state.compare.preview.error = None;
            state.compare.preview.file = None;
            state.compare.preview.path = None;
            state.compare.preview.side = None;
        }
        DiffOwner::HistoryPreview => {
            state.history.preview.loading = true;
            state.history.preview.error = None;
            state.history.preview.file = None;
            state.history.preview.path = None;
            state.history.preview.side = None;
        }
        DiffOwner::BranchComparePreview => {
            state.branch_compare.preview.loading = true;
            state.branch_compare.preview.error = None;
            state.branch_compare.preview.file = None;
            state.branch_compare.preview.path = None;
            state.branch_compare.preview.side = None;
        }
        DiffOwner::StashPreview => {
            state.stash.preview.loading = true;
            state.stash.preview.error = None;
            state.stash.preview.file = None;
            state.stash.preview.path = None;
            state.stash.preview.side = None;
        }
    }
}

/// Current write target in the Changes or File Diff view.
fn current_action_target(state: &GitWorkspaceState) -> Option<(state::ChangesSide, RepoPath)> {
    match &state.view {
        ViewState::Changes { .. } => state.selected_change().map(|row| (row.side, row.path)),
        ViewState::FileDiff { .. } => state.file_diff_target(),
        _ => None,
    }
}

/// Resolve a mode-only action to its file, operation, and expected diff hash.
fn mode_action_target(
    state: &GitWorkspaceState,
    action: render::ChangesAction,
) -> Option<(RepoPath, PatchOp, String)> {
    let (side, path, patch) = match &state.view {
        ViewState::Changes { .. } => {
            let row = state.selected_change()?;
            let preview = &state.changes.preview;
            if preview.side != Some(row.side) || preview.path.as_ref() != Some(&row.path) {
                return None;
            }
            let patch = preview.patch.as_ref()?;
            (row.side, row.path, patch)
        }
        ViewState::FileDiff { .. } => {
            let (side, path) = state.file_diff_target()?;
            if state
                .file_diff
                .path
                .as_ref()
                .is_some_and(|loaded| *loaded != path)
            {
                return None;
            }
            let patch = state.file_diff.patch.as_ref()?;
            (side, path, patch)
        }
        _ => return None,
    };
    if !patch.has_hunks() || patch.parsed.mode_change.is_none() {
        return None;
    }
    let (expected_side, op) = match action {
        render::ChangesAction::StageMode => (state::ChangesSide::Unstaged, PatchOp::Stage),
        render::ChangesAction::UnstageMode => (state::ChangesSide::Staged, PatchOp::Unstage),
        render::ChangesAction::DiscardMode => (state::ChangesSide::Unstaged, PatchOp::Discard),
        _ => return None,
    };
    if side != expected_side {
        return None;
    }
    Some((path, op, patch.hash.clone()))
}

/// Open an initialized submodule as its own repository in the workspace.
fn open_submodule_workspace(state: &mut GitWorkspaceState, path: &RepoPath, now: Instant) -> bool {
    let full = state.repo.root.join(path.as_path());
    match discover(&full) {
        Ok(ctx) if same_repo_path(&ctx.root, &full) => {
            state.switch_repo(ctx);
            state.view = ViewState::Changes {
                filter: ChangesFilter::All,
                selected: None,
                scroll: 0,
            };
            state.bump_generation();
            true
        }
        Ok(_) | Err(_) => {
            ops::show_notice(
                state,
                false,
                "submodule is not initialized — run git submodule update --init",
                now,
            );
            true
        }
    }
}

/// Perform a Changes/File Diff action. Returns whether the pane should redraw.
fn perform_action(
    state: &mut GitWorkspaceState,
    writer: &ops::GitWriter,
    dialog_tx: &std::sync::mpsc::Sender<ops::DialogOutcome>,
    session: &str,
    action: render::ChangesAction,
    now: Instant,
) -> bool {
    let in_changes = matches!(state.view, ViewState::Changes { .. });
    let target = current_action_target(state);
    match action {
        render::ChangesAction::OpenDiff => {
            if in_changes
                && let Some(row) = state.selected_change()
                && row.submodule
            {
                return open_submodule_workspace(state, &row.path, now);
            }
            let Some((side, path)) = target else {
                return false;
            };
            if !in_changes {
                return false;
            }
            let pair = state.pair_for(side);
            state.push_view(ViewState::FileDiff {
                pair,
                path,
                scroll: 0,
            });
            true
        }
        render::ChangesAction::KeepOurs
        | render::ChangesAction::KeepTheirs
        | render::ChangesAction::KeepFile
        | render::ChangesAction::DeleteFile
        | render::ChangesAction::MarkResolved => {
            perform_conflict_action(state, writer, dialog_tx, session, action, now)
        }
        render::ChangesAction::OpenEditor => perform_conflict_editor(state, session, now),
        render::ChangesAction::Stage => {
            let Some((side, path)) = target else {
                return false;
            };
            if matches!(
                side,
                state::ChangesSide::Staged | state::ChangesSide::Conflicted
            ) {
                return false;
            }
            let job = ops::WriteJob::Stage {
                repo: state.repo.clone(),
                paths: vec![path],
            };
            let _ = ops::submit_write(state, writer, job, now);
            true
        }
        render::ChangesAction::Unstage => {
            let Some((side, path)) = target else {
                return false;
            };
            if side != state::ChangesSide::Staged {
                return false;
            }
            let job = ops::WriteJob::Unstage {
                repo: state.repo.clone(),
                paths: vec![path],
            };
            let _ = ops::submit_write(state, writer, job, now);
            true
        }
        render::ChangesAction::Discard => {
            let Some((side, path)) = target else {
                return false;
            };
            if side != state::ChangesSide::Unstaged {
                return false;
            }
            let job = ops::DialogJob::Discard {
                repo: state.repo.clone(),
                paths: vec![path],
            };
            let _ = ops::start_dialog(state, dialog_tx, session, job, now);
            true
        }
        render::ChangesAction::StageMode
        | render::ChangesAction::UnstageMode
        | render::ChangesAction::DiscardMode => {
            let Some((path, op, expected_hash)) = mode_action_target(state, action) else {
                return false;
            };
            if op == PatchOp::Discard {
                let request = ops::discard_mode_confirmation(&path);
                let job = ops::DialogJob::DiscardMode {
                    repo: state.repo.clone(),
                    path,
                    expected_hash,
                    request,
                };
                let _ = ops::start_dialog(state, dialog_tx, session, job, now);
            } else {
                let job = ops::WriteJob::Mode {
                    repo: state.repo.clone(),
                    path,
                    op,
                    expected_hash,
                };
                let _ = ops::submit_write(state, writer, job, now);
            }
            true
        }
        render::ChangesAction::History => {
            let Some((_, path)) = target else {
                return false;
            };
            open_file_history(state, path)
        }
        render::ChangesAction::Blame => {
            let ViewState::FileDiff { pair, path, .. } = &state.view else {
                return false;
            };
            let path = path.clone();
            let rev = match &pair.new {
                DiffSide::Rev(oid) => Some(oid.clone()),
                _ => None,
            };
            open_blame(state, path, rev)
        }
        render::ChangesAction::Back => state.back(),
        render::ChangesAction::Commit => {
            if !in_changes {
                return false;
            }
            if state
                .changes
                .status
                .as_ref()
                .is_none_or(|status| status.staged.is_empty())
            {
                return false;
            }
            let job = ops::DialogJob::Commit {
                repo: state.repo.clone(),
            };
            let _ = ops::start_dialog(state, dialog_tx, session, job, now);
            true
        }
        render::ChangesAction::Amend => {
            if !in_changes || !state.amend_enabled() {
                return false;
            }
            if refuse_in_progress_action(state, now) {
                return true;
            }
            let job = ops::DialogJob::Amend {
                repo: state.repo.clone(),
            };
            let _ = ops::start_dialog(state, dialog_tx, session, job, now);
            true
        }
    }
}

/// What the user asked for on a conflicted path; resolved to a concrete
/// write kind from the fresh conflict snapshot.
enum ConflictIntent {
    Action(render::ChangesAction),
    Side(conflict::Side),
    MarkResolved,
}

/// Resolve a conflict action to its write kind for `kind` and `labels`.
fn conflict_write_kind_for_intent(
    intent: &ConflictIntent,
    kind: conflict::ConflictKind,
    labels: &conflict::SideLabels,
) -> Option<conflict_action::ConflictWriteKind> {
    let both = kind.has_ours() && kind.has_theirs();
    let one = kind.has_ours() || kind.has_theirs();
    match intent {
        ConflictIntent::Action(render::ChangesAction::KeepOurs) if both => {
            Some(conflict_action::ConflictWriteKind::TakeSide {
                side: conflict::Side::Ours,
                side_label: conflict_action::truncate_side_label(&labels.ours),
            })
        }
        ConflictIntent::Action(render::ChangesAction::KeepTheirs) if both => {
            Some(conflict_action::ConflictWriteKind::TakeSide {
                side: conflict::Side::Theirs,
                side_label: conflict_action::truncate_side_label(&labels.theirs),
            })
        }
        ConflictIntent::Action(render::ChangesAction::KeepFile) if one => {
            Some(conflict_action::ConflictWriteKind::KeepFile)
        }
        ConflictIntent::Action(render::ChangesAction::DeleteFile) if !both => {
            Some(conflict_action::ConflictWriteKind::DeleteFile)
        }
        ConflictIntent::Action(render::ChangesAction::MarkResolved)
        | ConflictIntent::MarkResolved
            if one =>
        {
            Some(conflict_action::ConflictWriteKind::MarkResolved)
        }
        ConflictIntent::Side(side) => conflict_action::action_for_side(kind, *side, labels),
        _ => None,
    }
}

/// Capture the conflict expectation and either confirm or submit the write.
/// The action is rebuilt from the freshly read kind and labels; if the kind
/// changed since render, abort and refresh.
fn start_conflict_write(
    state: &mut GitWorkspaceState,
    writer: &ops::GitWriter,
    dialog_tx: &std::sync::mpsc::Sender<ops::DialogOutcome>,
    session: &str,
    intent: ConflictIntent,
    now: Instant,
) -> bool {
    let Some((path, rendered_kind)) = state
        .selected_conflict_entry()
        .map(|entry| (entry.path.clone(), entry.kind))
    else {
        return false;
    };
    // TODO(perf): `expectation`, `side_labels`, and the marker scan run git
    // reads on the UI thread for each conflict action; move them to the
    // reader/writer workers if conflict actions start feeling sluggish.
    let expected = match conflict::expectation(&state.repo, &path) {
        Ok(Some(expected)) => expected,
        Ok(None) => {
            ops::show_notice(
                state,
                false,
                format!("{} is no longer conflicted", path.display_lossy()),
                now,
            );
            return true;
        }
        Err(error) => {
            ops::show_notice(state, false, ops::format_plain_error(error), now);
            return true;
        }
    };
    if expected.entry.kind != rendered_kind {
        ops::show_notice(state, false, "conflict changed — review again", now);
        state.bump_generation();
        return true;
    }
    let labels = conflict::side_labels(
        &state.repo,
        detect_in_progress(&state.repo).map(|operation| operation.kind),
    );
    let Some(action) = conflict_write_kind_for_intent(&intent, expected.entry.kind, &labels) else {
        return false;
    };
    if matches!(action, conflict_action::ConflictWriteKind::KeepFile)
        && !state.repo.root.join(path.as_path()).is_file()
    {
        ops::show_notice(state, false, "file is missing — use Delete file", now);
        return true;
    }
    let file_path = state.repo.root.join(path.as_path());
    let marker_scan = conflict::scan_conflict_markers(&file_path);
    let file_missing = !file_path.exists();
    if let Some(request) =
        conflict_action::confirm_request(&path, &action, marker_scan, file_missing, &labels)
    {
        let job = ops::DialogJob::Conflict {
            repo: state.repo.clone(),
            path,
            action,
            expected,
            request,
        };
        let _ = ops::start_dialog(state, dialog_tx, session, job, now);
    } else {
        let job = ops::WriteJob::Conflict {
            repo: state.repo.clone(),
            path,
            action,
            expected,
        };
        let _ = ops::submit_write(state, writer, job, now);
    }
    true
}

fn perform_conflict_action(
    state: &mut GitWorkspaceState,
    writer: &ops::GitWriter,
    dialog_tx: &std::sync::mpsc::Sender<ops::DialogOutcome>,
    session: &str,
    action: render::ChangesAction,
    now: Instant,
) -> bool {
    if state.selected_conflict_entry().is_none() {
        return false;
    }
    start_conflict_write(
        state,
        writer,
        dialog_tx,
        session,
        ConflictIntent::Action(action),
        now,
    )
}

fn perform_conflict_editor(state: &mut GitWorkspaceState, session: &str, now: Instant) -> bool {
    let Some(entry) = state.selected_conflict_entry().cloned() else {
        return false;
    };
    conflict_action::open_in_editor(state, session, &entry.path, now)
}

fn perform_conflict_side(
    state: &mut GitWorkspaceState,
    writer: &ops::GitWriter,
    dialog_tx: &std::sync::mpsc::Sender<ops::DialogOutcome>,
    session: &str,
    side: conflict::Side,
    now: Instant,
) -> bool {
    if state.selected_conflict_entry().is_none() {
        return false;
    }
    start_conflict_write(
        state,
        writer,
        dialog_tx,
        session,
        ConflictIntent::Side(side),
        now,
    )
}

/// `a` marks the selected conflict resolved when a conflicted row is active.
fn perform_conflict_mark_if_selected(
    state: &mut GitWorkspaceState,
    writer: &ops::GitWriter,
    dialog_tx: &std::sync::mpsc::Sender<ops::DialogOutcome>,
    session: &str,
    now: Instant,
) -> Option<bool> {
    let entry = state.selected_conflict_entry()?;
    if !(entry.kind.has_ours() || entry.kind.has_theirs()) {
        return None;
    }
    Some(start_conflict_write(
        state,
        writer,
        dialog_tx,
        session,
        ConflictIntent::MarkResolved,
        now,
    ))
}

fn open_ignore_menu(
    state: &mut GitWorkspaceState,
    dialog_tx: &std::sync::mpsc::Sender<ops::DialogOutcome>,
    session: &str,
    now: Instant,
) -> bool {
    let Some(row) = state.selected_change() else {
        return false;
    };
    if row.side != state::ChangesSide::Untracked {
        return false;
    }
    let job = ops::DialogJob::IgnoreMenu {
        repo: state.repo.clone(),
        path: row.path,
    };
    ops::start_dialog(state, dialog_tx, session, job, now).is_ok()
}

fn open_conflict_menu(
    state: &mut GitWorkspaceState,
    dialog_tx: &std::sync::mpsc::Sender<ops::DialogOutcome>,
    session: &str,
    now: Instant,
) -> bool {
    let Some(entry) = state.selected_conflict_entry().cloned() else {
        return false;
    };
    let expected = match conflict::expectation(&state.repo, &entry.path) {
        Ok(Some(expected)) => expected,
        Ok(None) => {
            ops::show_notice(
                state,
                false,
                format!("{} is no longer conflicted", entry.path.display_lossy()),
                now,
            );
            return true;
        }
        Err(error) => {
            ops::show_notice(state, false, ops::format_plain_error(error), now);
            return true;
        }
    };
    if expected.entry.kind != entry.kind {
        ops::show_notice(state, false, "conflict changed — review again", now);
        state.bump_generation();
        return true;
    }
    let labels = conflict::side_labels(
        &state.repo,
        detect_in_progress(&state.repo).map(|operation| operation.kind),
    );
    let job = ops::DialogJob::ConflictMenu {
        repo: state.repo.clone(),
        path: entry.path,
        kind: expected.entry.kind,
        labels,
        expected,
    };
    let _ = ops::start_dialog(state, dialog_tx, session, job, now);
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PatchActionKind {
    Stage,
    Unstage,
    Discard,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PatchOwner {
    FileDiff,
    ChangesPreview,
}

fn patch_action_from_link(link: render::HunkLink) -> PatchActionKind {
    match link {
        render::HunkLink::Stage => PatchActionKind::Stage,
        render::HunkLink::Unstage => PatchActionKind::Unstage,
        render::HunkLink::Discard => PatchActionKind::Discard,
    }
}

#[allow(clippy::too_many_arguments)]
fn dispatch_patch_action(
    state: &mut GitWorkspaceState,
    writer: &ops::GitWriter,
    dialog_tx: &std::sync::mpsc::Sender<ops::DialogOutcome>,
    session: &str,
    owner: PatchOwner,
    path: RepoPath,
    side: state::ChangesSide,
    source: PatchSource,
    hash: String,
    hunk: usize,
    selection: Vec<LineRef>,
    action: PatchActionKind,
    discard_request: Option<ops::ConfirmRequest>,
    now: Instant,
) -> bool {
    let allowed = match action {
        PatchActionKind::Stage => {
            source == PatchSource::Unstaged && side == state::ChangesSide::Unstaged
        }
        PatchActionKind::Unstage => {
            source == PatchSource::Staged && side == state::ChangesSide::Staged
        }
        PatchActionKind::Discard => {
            source == PatchSource::Unstaged && side == state::ChangesSide::Unstaged
        }
    };
    if !allowed {
        return false;
    }
    if owner == PatchOwner::FileDiff
        && let Some(patch) = state.file_diff.patch.as_mut()
    {
        patch.keep_hunk = Some(hunk);
        if action != PatchActionKind::Discard {
            patch.selected.clear();
            patch.anchor = None;
        }
    }
    match action {
        PatchActionKind::Stage | PatchActionKind::Unstage => {
            let op = if action == PatchActionKind::Stage {
                PatchOp::Stage
            } else {
                PatchOp::Unstage
            };
            let job = ops::WriteJob::Patch {
                repo: state.repo.clone(),
                path,
                op,
                selection,
                expected_hash: hash,
            };
            let _ = ops::submit_write(state, writer, job, now);
            true
        }
        PatchActionKind::Discard => {
            let Some(request) = discard_request else {
                return false;
            };
            let job = ops::DialogJob::DiscardPatch {
                repo: state.repo.clone(),
                path,
                selection,
                expected_hash: hash,
                request,
            };
            let _ = ops::start_dialog(state, dialog_tx, session, job, now);
            true
        }
    }
}

fn perform_hunk_click(
    state: &mut GitWorkspaceState,
    writer: &ops::GitWriter,
    dialog_tx: &std::sync::mpsc::Sender<ops::DialogOutcome>,
    session: &str,
    owner: PatchOwner,
    click: render::HunkClick,
    now: Instant,
) -> bool {
    let action = patch_action_from_link(click.link);
    match owner {
        PatchOwner::FileDiff => {
            let Some((side, path)) = state.file_diff_target() else {
                return false;
            };
            let Some(patch) = state.file_diff.patch.as_ref() else {
                return false;
            };
            if !patch.has_hunks() {
                return false;
            }
            let selection = patch.hunk_changed_lines(click.hunk);
            if selection.is_empty() {
                return false;
            }
            let source = patch.source;
            let hash = patch.hash.clone();
            let request = (action == PatchActionKind::Discard)
                .then(|| ops::discard_lines_confirmation(&path, patch, &selection));
            dispatch_patch_action(
                state, writer, dialog_tx, session, owner, path, side, source, hash, click.hunk,
                selection, action, request, now,
            )
        }
        PatchOwner::ChangesPreview => {
            let Some(row) = state.selected_change() else {
                return false;
            };
            let path = row.path.clone();
            if state.changes.preview.path.as_ref() != Some(&path) {
                return false;
            }
            let Some(patch) = state.changes.preview.patch.as_ref() else {
                return false;
            };
            if !patch.has_hunks() {
                return false;
            }
            let selection = patch.hunk_changed_lines(click.hunk);
            if selection.is_empty() {
                return false;
            }
            let source = patch.source;
            let hash = patch.hash.clone();
            let request = (action == PatchActionKind::Discard)
                .then(|| ops::discard_lines_confirmation(&path, patch, &selection));
            dispatch_patch_action(
                state, writer, dialog_tx, session, owner, path, row.side, source, hash, click.hunk,
                selection, action, request, now,
            )
        }
    }
}

fn perform_file_diff_patch_key(
    state: &mut GitWorkspaceState,
    writer: &ops::GitWriter,
    dialog_tx: &std::sync::mpsc::Sender<ops::DialogOutcome>,
    session: &str,
    action: render::ChangesAction,
    now: Instant,
) -> Option<bool> {
    let action = match action {
        render::ChangesAction::Stage => PatchActionKind::Stage,
        render::ChangesAction::Unstage => PatchActionKind::Unstage,
        render::ChangesAction::Discard => PatchActionKind::Discard,
        _ => return None,
    };
    let (side, path) = state.file_diff_target()?;
    let patch = state.file_diff.patch.as_ref()?;
    if !patch.has_hunks() {
        return None;
    }
    let Some((hunk, selection)) = patch.selection_or_hunk() else {
        return Some(false);
    };
    let source = patch.source;
    let hash = patch.hash.clone();
    let request = (action == PatchActionKind::Discard)
        .then(|| ops::discard_lines_confirmation(&path, patch, &selection));
    Some(dispatch_patch_action(
        state,
        writer,
        dialog_tx,
        session,
        PatchOwner::FileDiff,
        path,
        side,
        source,
        hash,
        hunk,
        selection,
        action,
        request,
        now,
    ))
}

fn perform_diff_or_whole_file_action(
    state: &mut GitWorkspaceState,
    writer: &ops::GitWriter,
    dialog_tx: &std::sync::mpsc::Sender<ops::DialogOutcome>,
    session: &str,
    action: render::ChangesAction,
    now: Instant,
) -> bool {
    if matches!(state.view, ViewState::FileDiff { .. })
        && let Some(redraw) =
            perform_file_diff_patch_key(state, writer, dialog_tx, session, action, now)
    {
        return redraw;
    }
    perform_action(state, writer, dialog_tx, session, action, now)
}

fn reveal_file_diff_cursor(state: &mut GitWorkspaceState, height: usize) {
    if height == 0 {
        return;
    }
    let Some(row_index) = state
        .file_diff
        .patch
        .as_ref()
        .and_then(|patch| patch.cursor.and_then(|line| patch.row_for_line(line)))
    else {
        return;
    };
    if let ViewState::FileDiff { scroll, .. } = &mut state.view {
        if row_index < *scroll {
            *scroll = row_index;
        } else if row_index >= *scroll + height {
            *scroll = row_index + 1 - height;
        }
    }
}

fn advance_graph_search(state: &mut GitWorkspaceState, initial: bool, now: Instant) -> bool {
    let Some(search) = state.graph_search.clone() else {
        return false;
    };
    if let Some(active) = &mut state.graph_search {
        active.needs_resolve = false;
    }
    let query = search.query.clone();
    let candidate = if initial {
        state.graph.first_match(&query)
    } else {
        state.graph.next_match_after(&query, search.cursor.as_ref())
    };
    if let Some(oid) = candidate {
        if let Some(active) = &mut state.graph_search {
            active.pending = false;
            active.cursor = Some(oid.clone());
        }
        if let ViewState::Graph { selected, .. } = &mut state.view {
            *selected = Some(oid);
        }
        return true;
    }
    let can_load = state.graph.has_more && state.graph.commits.len() < 2000;
    if can_load {
        if let Some(active) = &mut state.graph_search {
            active.pending = true;
        }
        return false;
    }
    if !initial && let Some(oid) = state.graph.first_match(&query) {
        if let Some(active) = &mut state.graph_search {
            active.pending = false;
            active.cursor = Some(oid.clone());
        }
        if let ViewState::Graph { selected, .. } = &mut state.view {
            *selected = Some(oid);
        }
        return true;
    }
    if let Some(active) = &mut state.graph_search {
        active.pending = false;
    }
    ops::show_notice(state, false, format!("no commit matches {query}"), now);
    false
}

fn perform_sync_action(
    state: &mut GitWorkspaceState,
    writer: &ops::GitWriter,
    dialog_tx: &std::sync::mpsc::Sender<ops::DialogOutcome>,
    session: &str,
    action: render::SyncAction,
    now: Instant,
) -> bool {
    if let Some(reason) = render::sync_disabled_reason(state, action) {
        ops::show_notice(
            state,
            false,
            format!("cannot {}: {reason}", action.label().to_lowercase()),
            now,
        );
        return true;
    }
    match action {
        render::SyncAction::Fetch => {
            let job = ops::DialogJob::Fetch {
                repo: state.repo.clone(),
            };
            let _ = ops::start_dialog(state, dialog_tx, session, job, now);
            true
        }
        render::SyncAction::FetchAll => {
            let _ = ops::submit_write(
                state,
                writer,
                ops::WriteJob::Fetch {
                    repo: state.repo.clone(),
                    remote: None,
                    cancel: None,
                },
                now,
            );
            true
        }
        render::SyncAction::Pull => {
            if refuse_in_progress_action(state, now) {
                return true;
            }
            let _ = ops::submit_write(
                state,
                writer,
                ops::WriteJob::Pull {
                    repo: state.repo.clone(),
                    strategy: PullStrategy::FastForward,
                    cancel: None,
                },
                now,
            );
            true
        }
        render::SyncAction::Push => {
            if refuse_in_progress_action(state, now) {
                return true;
            }
            let destination_differs = match &state.repo.head {
                Head::Branch(branch) => sync::default_push_remote(&state.repo, branch)
                    .ok()
                    .flatten()
                    .and_then(|remote| {
                        sync::push_destination(&state.repo, branch, &remote)
                            .ok()
                            .map(|destination| destination != *branch)
                    })
                    .unwrap_or(false),
                _ => false,
            };
            if state.repo.upstream.is_some() && !destination_differs {
                let _ = ops::submit_write(
                    state,
                    writer,
                    ops::WriteJob::Push {
                        repo: state.repo.clone(),
                        remote: None,
                        destination: None,
                        set_upstream: false,
                        cancel: None,
                    },
                    now,
                );
            } else {
                let job = ops::DialogJob::Push {
                    repo: state.repo.clone(),
                };
                let _ = ops::start_dialog(state, dialog_tx, session, job, now);
            }
            true
        }
    }
}

/// Selected file path carried by a view, used to prefill the Graph path filter.
fn selected_file_in_view(view: &ViewState) -> Option<RepoPath> {
    match view {
        ViewState::Changes {
            selected: Some((_, path)),
            ..
        } => Some(path.clone()),
        ViewState::FileDiff { path, .. } => Some(path.clone()),
        ViewState::Commit {
            selected_file: Some(path),
            ..
        } => Some(path.clone()),
        ViewState::Compare {
            selected: Some(path),
            ..
        } => Some(path.clone()),
        ViewState::History { path, .. } => Some(path.clone()),
        ViewState::Blob { path, .. } => Some(path.clone()),
        ViewState::BranchCompare {
            selected_file: Some(path),
            ..
        } => Some(path.clone()),
        ViewState::Blame { path, .. } => Some(path.clone()),
        ViewState::Stash {
            selected: Some((_, path)),
            ..
        } => Some(path.clone()),
        ViewState::SessionChanges {
            selected: Some(path),
            ..
        } => Some(path.clone()),
        _ => None,
    }
}

fn previous_view_file(state: &GitWorkspaceState) -> Option<RepoPath> {
    state.back.last().and_then(selected_file_in_view)
}

fn perform_graph_filter_action(
    state: &mut GitWorkspaceState,
    action: render::GraphFilterAction,
) -> bool {
    let mut filter = state.graph.filter.clone();
    match action {
        render::GraphFilterAction::RemoveAuthor => filter.author = None,
        render::GraphFilterAction::RemovePath(index) => {
            if index >= filter.paths.len() {
                return false;
            }
            filter.paths.remove(index);
        }
        render::GraphFilterAction::RemoveSince => filter.since = None,
        render::GraphFilterAction::RemoveUntil => filter.until = None,
        render::GraphFilterAction::RemovePickaxe => filter.pickaxe = None,
        render::GraphFilterAction::Clear => filter = state::GraphFilter::default(),
    }
    state.set_graph_filter(filter)
}

/// Whether the signature already loaded for `target` can be reused. Signature
/// validity depends only on the immutable commit oid, not the generation.
fn signature_cached(state: &GitWorkspaceState, target: &Oid) -> bool {
    state.commit.signature.oid.as_ref() == Some(target) && state.commit.signature.status.is_some()
}

fn cancel_graph_search(state: &mut GitWorkspaceState) -> bool {
    let Some(token) = state.graph.cancel.take() else {
        return false;
    };
    state.graph.hidden_cancel = false;
    token.cancel();
    true
}

/// Cancel an in-flight filtered graph page when the Graph view is no longer
/// showing. The cancellation is silent: hiding the view never shows the
/// user-cancelled "Search cancelled" state or discards the first page's
/// pending generation. Unfiltered pages are fast and left to complete.
fn cancel_graph_when_hidden(
    state: &mut GitWorkspaceState,
    submitted_graph: &mut Option<(u64, usize)>,
) {
    if matches!(state.view, ViewState::Graph { .. }) {
        return;
    }
    if !state.graph.filter.is_active() {
        return;
    }
    if let Some(token) = state.graph.cancel.take() {
        token.cancel();
        state.graph.hidden_cancel = true;
    }
    if submitted_graph.is_some() {
        state.graph.loading = false;
        state.graph.loading_more = false;
    }
}

/// Apply one background GraphPage result, returning whether to redraw.
fn apply_graph_page_result(
    state: &mut GitWorkspaceState,
    submitted_graph: &mut Option<(u64, usize)>,
    generation: u64,
    repo_root: &Path,
    skip: usize,
    result: Result<(rex_explorer_core::git::commit::CommitPage, bool), ops::GraphPageError>,
) -> bool {
    let submitted = *submitted_graph == Some((generation, skip));
    if submitted {
        *submitted_graph = None;
    }
    if generation != state.generation || repo_root != state.repo.root {
        return false;
    }
    match result {
        Ok((page, shallow)) => {
            let simplified = page.simplified;
            state.graph.apply_page(generation, skip, page, shallow);
            state.graph.simplified = simplified;
            if skip == 0 {
                state.graph.loading = false;
                state.resolve_graph_selection();
            } else {
                state.graph.loading_more = false;
            }
            if state
                .graph_search
                .as_ref()
                .is_some_and(|search| search.pending)
                && matches!(state.view, ViewState::Graph { .. })
            {
                let initial = state
                    .graph_search
                    .as_ref()
                    .is_some_and(|search| search.cursor.is_none());
                let now = Instant::now();
                if advance_graph_search(state, initial, now) {
                    let (rows, _) = crate::viewer::terminal_size().unwrap_or((24, 80));
                    state.reveal_selected_graph(render::graph_list_height(rows));
                }
            }
            true
        }
        Err(ops::GraphPageError::Cancelled) => {
            if !submitted {
                return false;
            }
            let hidden = std::mem::take(&mut state.graph.hidden_cancel);
            state.graph.cancel = None;
            if skip == 0 {
                state.graph.loading = false;
            } else {
                state.graph.loading_more = false;
            }
            if hidden {
                return true;
            }
            state.graph.paused = true;
            state.graph.paused_at = Some(generation);
            state.graph.cancelled = true;
            state.graph.retry_load_more = false;
            if let Some(search) = &mut state.graph_search {
                search.pending = false;
            }
            true
        }
        Err(ops::GraphPageError::Failed(error)) => {
            state.graph.cancel = None;
            state.graph.hidden_cancel = false;
            state.graph.paused = false;
            state.graph.paused_at = None;
            state.graph.retry_load_more = false;
            if skip == 0 {
                state.graph.loading = false;
                state.graph.generation = Some(generation);
                state.graph.cancelled = false;
            } else {
                state.graph.loading_more = false;
            }
            state.graph.error = Some(error);
            if let Some(search) = &mut state.graph_search {
                search.pending = false;
            }
            true
        }
    }
}

/// Clear the paused-after-cancel latch once a refresh, filter change, or repo
/// switch bumps the generation past the one that was cancelled. A first-page
/// cancel has no latched `generation`, so `paused_at` keeps the latch held
/// until the user actually moves on.
fn sync_graph_generation(state: &mut GitWorkspaceState) {
    if state.graph.generation != Some(state.generation) {
        let user_paused = state
            .graph
            .paused_at
            .is_some_and(|paused_at| state.generation == paused_at);
        if !user_paused {
            state.graph.paused = false;
            state.graph.paused_at = None;
            state.graph.retry_load_more = false;
        }
    }
}

/// Skip offset for the next automatic or requested graph page, if any.
fn graph_want_skip(state: &GitWorkspaceState, size: Option<(usize, usize)>) -> Option<usize> {
    if state.graph.paused {
        return None;
    }
    if state.graph.generation != Some(state.generation) {
        return Some(0);
    }
    if state.graph.retry_load_more {
        return Some(state.graph.commits.len());
    }
    if !(state.graph.has_more && !state.graph.loading_more && state.graph.error.is_none()) {
        return None;
    }
    let search_pending = state
        .graph_search
        .as_ref()
        .is_some_and(|search| search.pending);
    let top = match &state.view {
        ViewState::Graph { top, .. } => *top,
        _ => 0,
    };
    let near_end = list_near_end(size, render::graph_list_height, top, state.graph.rows.len());
    if (search_pending && state.graph.commits.len() < 2000) || near_end {
        Some(state.graph.commits.len())
    } else {
        None
    }
}

/// Clicking `Load more` after a cancelled search resumes loading once.
fn resume_graph_load_more(state: &mut GitWorkspaceState) -> bool {
    if !(state.graph.paused || state.graph.cancelled) {
        return false;
    }
    state.graph.paused = false;
    state.graph.paused_at = None;
    state.graph.cancelled = false;
    state.graph.retry_load_more = true;
    true
}

fn perform_graph_action(
    state: &mut GitWorkspaceState,
    action: render::GraphAction,
    clipboard: &ops::ClipboardWorker,
) -> bool {
    match action {
        render::GraphAction::OpenDetails => {
            let Some(oid) = state
                .selected_graph_commit()
                .map(|commit| commit.id.clone())
            else {
                return false;
            };
            state.commit = state::CommitViewState::default();
            state.commit.loading = true;
            state.push_view(ViewState::Commit {
                id: oid,
                selected_file: None,
                scroll: 0,
            });
            true
        }
        render::GraphAction::Reflog => open_reflog_view(state),
        render::GraphAction::Compare => false,
        render::GraphAction::NewBranch => false,
        render::GraphAction::CopySha => {
            let Some(oid) = state
                .selected_graph_commit()
                .map(|commit| commit.id.clone())
            else {
                return false;
            };
            clipboard.submit(oid.as_str().to_string());
            false
        }
    }
}

fn perform_worktrees_action(
    state: &mut GitWorkspaceState,
    _writer: &ops::GitWriter,
    dialog_tx: &std::sync::mpsc::Sender<ops::DialogOutcome>,
    session: &str,
    tab_worker: &ops::TabWorker,
    action: render::WorktreesAction,
    now: Instant,
) -> bool {
    match action {
        render::WorktreesAction::Switch => {
            let Some(row) = state.selected_worktree().cloned() else {
                return false;
            };
            if row.is_current
                || row.bare
                || row.missing
                || row.prunable.is_some()
                || row.path == state.repo.root
            {
                return false;
            }
            match discover(&row.path) {
                Ok(ctx) => {
                    state.switch_repo(ctx);
                    state.view = ViewState::Changes {
                        filter: ChangesFilter::All,
                        selected: None,
                        scroll: 0,
                    };
                    state.bump_generation();
                    true
                }
                Err(error) => {
                    ops::show_notice(
                        state,
                        false,
                        format!("cannot switch to worktree: {error}"),
                        now,
                    );
                    true
                }
            }
        }
        render::WorktreesAction::OpenInNewTab => {
            let Some(row) = state.selected_worktree().cloned() else {
                return false;
            };
            if row.missing || row.prunable.is_some() {
                return false;
            }
            if !tab_worker.submit(row.path.clone(), row.name.clone(), session.to_string()) {
                ops::show_notice(state, false, "cannot open a new tab right now", now);
                return true;
            }
            false
        }
        render::WorktreesAction::NewWorktree => {
            let job = ops::DialogJob::NewWorktree {
                repo: state.repo.clone(),
            };
            let _ = ops::start_dialog(state, dialog_tx, session, job, now);
            true
        }
        render::WorktreesAction::Remove => {
            let Some(row) = state.selected_worktree().cloned() else {
                return false;
            };
            if row.is_current || same_repo_path(&row.path, &state.repo.root) {
                ops::show_notice(
                    state,
                    false,
                    format!(
                        "refusing to remove the current worktree: {}",
                        row.path.display()
                    ),
                    now,
                );
                return true;
            }
            if !render::worktree_removable(&row) {
                return false;
            }
            let job = ops::DialogJob::RemoveWorktree {
                repo: state.repo.clone(),
                path: row.path,
                name: row.name,
                branch: row.branch,
            };
            let _ = ops::start_dialog(state, dialog_tx, session, job, now);
            true
        }
        render::WorktreesAction::OpenAgentSession => {
            let Some(row) = state.selected_worktree().cloned() else {
                return false;
            };
            let Some(link) = state.worktree_agent(&row.path).cloned() else {
                return false;
            };
            state.session = state::SessionChangesState::default();
            state.pending_session_block = Some(link.block_id);
            state.push_view(ViewState::SessionChanges {
                session_id: link.session_id.unwrap_or_default(),
                agent: link.agent,
                live: true,
                base_oid: None,
                worktree_path: link.worktree_path,
                selected: None,
                scroll: 0,
            });
            true
        }
        render::WorktreesAction::Prune => {
            let prunable = state
                .worktrees
                .rows
                .iter()
                .filter(|row| row.prunable.is_some())
                .count();
            if prunable == 0 {
                return false;
            }
            let job = ops::DialogJob::PruneWorktrees {
                repo: state.repo.clone(),
                prunable,
            };
            let _ = ops::start_dialog(state, dialog_tx, session, job, now);
            true
        }
    }
}

fn perform_commit_action(
    state: &mut GitWorkspaceState,
    action: render::CommitAction,
    clipboard: &ops::ClipboardWorker,
) -> bool {
    match action {
        render::CommitAction::CopySha => {
            let Some(oid) = state
                .commit
                .detail
                .as_ref()
                .map(|detail| detail.commit.id.clone())
            else {
                return false;
            };
            clipboard.submit(oid.as_str().to_string());
            false
        }
        render::CommitAction::OpenDiff => {
            let Some((pair, path, _)) = state.commit_diff_pair() else {
                return false;
            };
            state.push_view(ViewState::FileDiff {
                pair,
                path,
                scroll: 0,
            });
            true
        }
        render::CommitAction::History => {
            let Some(path) = state
                .selected_commit_file()
                .map(|change| change.path.clone())
            else {
                return false;
            };
            open_file_history(state, path)
        }
        render::CommitAction::Blame => {
            let Some(detail) = state.commit.detail.as_ref() else {
                return false;
            };
            let Some(path) = state
                .selected_commit_file()
                .map(|change| change.path.clone())
            else {
                return false;
            };
            let rev = Some(detail.commit.id.clone());
            open_blame(state, path, rev)
        }
        render::CommitAction::Parent(index) => {
            let Some(parent) = state
                .commit
                .detail
                .as_ref()
                .and_then(|detail| detail.commit.parents.get(index).cloned())
            else {
                return false;
            };
            state.commit = state::CommitViewState::default();
            state.commit.loading = true;
            state.push_view(ViewState::Commit {
                id: parent,
                selected_file: None,
                scroll: 0,
            });
            true
        }
        render::CommitAction::Back => state.back(),
        render::CommitAction::CompareHead
        | render::CommitAction::CompareTree
        | render::CommitAction::Revert
        | render::CommitAction::CherryPick
        | render::CommitAction::Checkout
        | render::CommitAction::Amend
        | render::CommitAction::Reset
        | render::CommitAction::NewBranch => false,
    }
}

/// Refuse revert/cherry-pick/checkout while another operation is in progress
/// (state files decide), with a footer notice pointing at the banner.
fn refuse_in_progress_action(state: &mut GitWorkspaceState, now: Instant) -> bool {
    let Some(operation) = detect_in_progress(&state.repo) else {
        return false;
    };
    let next = operation
        .kind
        .manual_hint()
        .unwrap_or("continue or abort it first");
    ops::show_notice(
        state,
        false,
        format!("{} in progress; {next}", operation.kind.command()),
        now,
    );
    true
}

/// The commit selected in the Graph or open in Commit Detail, with its
/// subject for the reset dialogs.
fn reset_target_for_view(state: &GitWorkspaceState) -> Option<(Oid, String)> {
    match &state.view {
        ViewState::Graph { .. } => state
            .selected_graph_commit()
            .map(|commit| (commit.id.clone(), commit.subject.clone())),
        ViewState::Commit { .. } => state
            .commit
            .detail
            .as_ref()
            .map(|detail| (detail.commit.id.clone(), detail.commit.subject.clone())),
        _ => None,
    }
}

fn start_reset_dialog(
    state: &mut GitWorkspaceState,
    dialog_tx: &std::sync::mpsc::Sender<ops::DialogOutcome>,
    session: &str,
    oid: Oid,
    subject: String,
    now: Instant,
) -> bool {
    if refuse_in_progress_action(state, now) {
        return true;
    }
    let job = ops::DialogJob::Reset {
        repo: state.repo.clone(),
        oid,
        subject,
    };
    let _ = ops::start_dialog(state, dialog_tx, session, job, now);
    true
}

/// `x`: reset the current branch to the selected commit (Graph) or the
/// commit shown in Commit Detail.
fn perform_reset_action(
    state: &mut GitWorkspaceState,
    dialog_tx: &std::sync::mpsc::Sender<ops::DialogOutcome>,
    session: &str,
    now: Instant,
) -> bool {
    let Some((oid, subject)) = reset_target_for_view(state) else {
        return false;
    };
    start_reset_dialog(state, dialog_tx, session, oid, subject, now)
}

/// Open the Commit row native menu (Graph right-click or `m`).
fn open_commit_menu(
    state: &mut GitWorkspaceState,
    dialog_tx: &std::sync::mpsc::Sender<ops::DialogOutcome>,
    session: &str,
    now: Instant,
) -> bool {
    let Some((oid, subject)) = reset_target_for_view(state) else {
        return false;
    };
    let job = ops::DialogJob::CommitMenu {
        repo: state.repo.clone(),
        oid,
        subject,
    };
    let _ = ops::start_dialog(state, dialog_tx, session, job, now);
    true
}

/// Open the tag action menu (push / delete / copy) for a tag chip.
fn open_tag_menu(
    state: &mut GitWorkspaceState,
    dialog_tx: &std::sync::mpsc::Sender<ops::DialogOutcome>,
    session: &str,
    name: &str,
    now: Instant,
) -> bool {
    let job = ops::DialogJob::TagMenu {
        repo: state.repo.clone(),
        name: name.to_string(),
    };
    let _ = ops::start_dialog(state, dialog_tx, session, job, now);
    true
}

fn perform_commit_git_action(
    state: &mut GitWorkspaceState,
    dialog_tx: &std::sync::mpsc::Sender<ops::DialogOutcome>,
    session: &str,
    action: render::CommitAction,
    now: Instant,
) -> bool {
    let Some(detail) = state.commit.detail.as_ref() else {
        return false;
    };
    let oid = detail.commit.id.clone();
    let subject = detail.commit.subject.clone();
    let parents = detail.commit.parents.clone();
    match action {
        render::CommitAction::Amend => {
            if !state.amend_enabled() || !state.viewing_head_commit() {
                return false;
            }
            if refuse_in_progress_action(state, now) {
                return true;
            }
            let job = ops::DialogJob::Amend {
                repo: state.repo.clone(),
            };
            let _ = ops::start_dialog(state, dialog_tx, session, job, now);
            true
        }
        render::CommitAction::CompareHead | render::CommitAction::CompareTree => {
            let target = if action == render::CommitAction::CompareHead {
                CompareTarget::Head
            } else {
                CompareTarget::WorkTree
            };
            state.compare = state::CompareState {
                loading: true,
                ..Default::default()
            };
            state.push_view(ViewState::Compare {
                commit: oid,
                target,
                selected: None,
                scroll: 0,
            });
            true
        }
        render::CommitAction::Revert | render::CommitAction::CherryPick => {
            if refuse_in_progress_action(state, now) {
                return true;
            }
            let job = if action == render::CommitAction::Revert {
                ops::DialogJob::Revert {
                    repo: state.repo.clone(),
                    oid,
                    subject,
                    parents,
                }
            } else {
                ops::DialogJob::CherryPick {
                    repo: state.repo.clone(),
                    oid,
                    subject,
                    parents,
                }
            };
            let _ = ops::start_dialog(state, dialog_tx, session, job, now);
            true
        }
        render::CommitAction::Checkout => {
            if refuse_in_progress_action(state, now) {
                return true;
            }
            let job = ops::DialogJob::CheckoutDetached {
                repo: state.repo.clone(),
                oid,
                subject,
            };
            let _ = ops::start_dialog(state, dialog_tx, session, job, now);
            true
        }
        render::CommitAction::Reset => {
            start_reset_dialog(state, dialog_tx, session, oid, subject, now)
        }
        render::CommitAction::NewBranch => {
            let job = ops::DialogJob::CreateBranch {
                repo: state.repo.clone(),
                source: BranchSource::Commit(oid),
            };
            let _ = ops::start_dialog(state, dialog_tx, session, job, now);
            true
        }
        _ => false,
    }
}

fn perform_stash_action(
    state: &mut GitWorkspaceState,
    dialog_tx: &std::sync::mpsc::Sender<ops::DialogOutcome>,
    session: &str,
    action: render::StashDetailAction,
    now: Instant,
) -> bool {
    match action {
        render::StashDetailAction::Back => state.back(),
        render::StashDetailAction::OpenDiff => {
            let Some((pair, path, _)) = state.stash_diff_target() else {
                return false;
            };
            state.push_view(ViewState::FileDiff {
                pair,
                path,
                scroll: 0,
            });
            true
        }
        render::StashDetailAction::Apply
        | render::StashDetailAction::Pop
        | render::StashDetailAction::Drop
        | render::StashDetailAction::Branch => {
            let Some(expected) = state.stash.detail.as_ref().map(|detail| detail.reference())
            else {
                return false;
            };
            let repo = state.repo.clone();
            let job = match action {
                render::StashDetailAction::Apply => ops::DialogJob::StashApply { repo, expected },
                render::StashDetailAction::Pop => ops::DialogJob::StashPop { repo, expected },
                render::StashDetailAction::Drop => ops::DialogJob::StashDrop { repo, expected },
                render::StashDetailAction::Branch => ops::DialogJob::StashBranch { repo, expected },
                _ => unreachable!(),
            };
            let _ = ops::start_dialog(state, dialog_tx, session, job, now);
            true
        }
    }
}

/// Apply a loaded Reflog page. Returns `true` when the reflog changed
/// between pages and the view must reload from page 0.
fn apply_reflog_page(
    state: &mut GitWorkspaceState,
    generation: u64,
    skip: usize,
    page: ReflogPage,
) -> bool {
    state.reflog.answered_pages.insert(skip);
    if skip == 0 {
        let pending = state.reflog.pending_selection.take();
        let has_more = page.has_more && !page.entries.is_empty();
        state.reflog.entries = page.entries;
        state.reflog.has_more = has_more;
        state.reflog.reason = page.reason;
        state.reflog.note = page.note;
        state.reflog.newest = page.newest;
        state.reflog.loading = false;
        state.reflog.loading_more = false;
        state.reflog.error = None;
        state.reflog.generation = Some(generation);
        state.restore_reflog_selection(pending);
        let (rows, _) = crate::viewer::terminal_size().unwrap_or((24, 80));
        state.reveal_selected_reflog(render::reflog_list_height(rows));
        return false;
    }
    if state.reflog.newest.is_none() || page.newest != state.reflog.newest {
        return true;
    }
    if page.entries.is_empty() {
        state.reflog.has_more = false;
        state.reflog.loading_more = false;
        state.reflog.note = page.note;
        state.reflog.error = None;
        state.reflog.generation = Some(generation);
        return false;
    }
    state.append_reflog_entries(page.entries);
    state.reflog.has_more = page.has_more;
    state.reflog.note = page.note;
    state.reflog.loading_more = false;
    state.reflog.error = None;
    state.reflog.generation = Some(generation);
    state.resolve_reflog_selection();
    false
}

/// Push the Reflog view for HEAD (Graph toolbar link and `g`).
fn open_reflog_view(state: &mut GitWorkspaceState) -> bool {
    state.reflog = state::ReflogState::default();
    state.push_view(ViewState::Reflog {
        ref_name: "HEAD".to_string(),
        selected: None,
        scroll: 0,
    });
    true
}

/// Open the Reflog row native menu (`m` or right-click).
fn open_reflog_menu(
    state: &mut GitWorkspaceState,
    dialog_tx: &std::sync::mpsc::Sender<ops::DialogOutcome>,
    session: &str,
    now: Instant,
) -> bool {
    let Some(entry) = state.selected_reflog_entry().cloned() else {
        return false;
    };
    let job = ops::DialogJob::ReflogMenu { entry };
    let _ = ops::start_dialog(state, dialog_tx, session, job, now);
    true
}

/// Open the Reflog ref picker (header `HEAD ▾` link).
fn open_reflog_ref_picker(
    state: &mut GitWorkspaceState,
    dialog_tx: &std::sync::mpsc::Sender<ops::DialogOutcome>,
    session: &str,
    now: Instant,
) -> bool {
    let ViewState::Reflog { ref_name, .. } = &state.view else {
        return false;
    };
    let current_ref = ref_name.clone();
    let job = ops::DialogJob::ReflogRefPicker {
        repo: state.repo.clone(),
        current_ref,
    };
    let _ = ops::start_dialog(state, dialog_tx, session, job, now);
    true
}

/// Existing dialog flow job for a Reflog row action that writes (Create
/// branch / Checkout detached / Reset). Read-only and Copy SHA return None.
fn reflog_action_job(
    state: &GitWorkspaceState,
    entry: &ReflogEntry,
    action: render::ReflogAction,
) -> Option<ops::DialogJob> {
    let repo = state.repo.clone();
    match action {
        render::ReflogAction::CreateBranch => Some(ops::DialogJob::CreateBranch {
            repo,
            source: BranchSource::Commit(entry.sha.clone()),
        }),
        render::ReflogAction::Checkout => Some(ops::DialogJob::CheckoutDetached {
            repo,
            oid: entry.sha.clone(),
            subject: entry.subject.clone(),
        }),
        render::ReflogAction::Reset => Some(ops::DialogJob::Reset {
            repo,
            oid: entry.sha.clone(),
            subject: entry.subject.clone(),
        }),
        _ => None,
    }
}

fn reflog_row_action_allowed(entry: &ReflogEntry, action: render::ReflogAction) -> bool {
    entry.exists || action == render::ReflogAction::CopySha
}

/// Run one Reflog row action against `entry`, reusing the existing branch,
/// checkout, and reset dialog flows.
#[allow(clippy::too_many_arguments)]
fn perform_reflog_entry_action(
    state: &mut GitWorkspaceState,
    dialog_tx: &std::sync::mpsc::Sender<ops::DialogOutcome>,
    session: &str,
    clipboard: &ops::ClipboardWorker,
    entry: &ReflogEntry,
    action: render::ReflogAction,
    now: Instant,
) -> bool {
    if !reflog_row_action_allowed(entry, action) {
        return false;
    }
    match action {
        render::ReflogAction::CopySha => {
            clipboard.submit(entry.sha.as_str().to_string());
            false
        }
        render::ReflogAction::OpenCommit => {
            if !entry.exists {
                return false;
            }
            state.commit = state::CommitViewState::default();
            state.commit.loading = true;
            state.push_view(ViewState::Commit {
                id: entry.sha.clone(),
                selected_file: None,
                scroll: 0,
            });
            true
        }
        render::ReflogAction::CreateBranch => {
            if !entry.exists {
                return false;
            }
            let Some(job) = reflog_action_job(state, entry, action) else {
                return false;
            };
            let _ = ops::start_dialog(state, dialog_tx, session, job, now);
            true
        }
        render::ReflogAction::Checkout => {
            if !entry.exists {
                return false;
            }
            if refuse_in_progress_action(state, now) {
                return true;
            }
            let Some(job) = reflog_action_job(state, entry, action) else {
                return false;
            };
            let _ = ops::start_dialog(state, dialog_tx, session, job, now);
            true
        }
        render::ReflogAction::Reset => {
            if !entry.exists {
                return false;
            }
            if refuse_in_progress_action(state, now) {
                return true;
            }
            let Some(job) = reflog_action_job(state, entry, action) else {
                return false;
            };
            let _ = ops::start_dialog(state, dialog_tx, session, job, now);
            true
        }
    }
}

/// Run a Reflog row action for the selected entry (buttons, Enter, `y`).
fn perform_reflog_action(
    state: &mut GitWorkspaceState,
    dialog_tx: &std::sync::mpsc::Sender<ops::DialogOutcome>,
    session: &str,
    clipboard: &ops::ClipboardWorker,
    action: render::ReflogAction,
    now: Instant,
) -> bool {
    let Some(entry) = state.selected_reflog_entry().cloned() else {
        return false;
    };
    perform_reflog_entry_action(state, dialog_tx, session, clipboard, &entry, action, now)
}

fn perform_checkout_branch(
    state: &mut GitWorkspaceState,
    dialog_tx: &std::sync::mpsc::Sender<ops::DialogOutcome>,
    session: &str,
    branch: &str,
    now: Instant,
) -> bool {
    if state.repo.head == rex_explorer_core::git::repo::Head::Branch(branch.to_string()) {
        ops::show_notice(state, false, format!("already on branch {branch}"), now);
        return true;
    }
    if refuse_in_progress_action(state, now) {
        return true;
    }
    let job = ops::DialogJob::CheckoutBranch {
        repo: state.repo.clone(),
        branch: branch.to_string(),
    };
    let _ = ops::start_dialog(state, dialog_tx, session, job, now);
    true
}

/// Push the Blame view for `path` at `rev` (or the working tree).
fn open_blame(state: &mut GitWorkspaceState, path: RepoPath, rev: Option<Oid>) -> bool {
    let cache_key = (state.repo.root.clone(), rev.clone(), path.clone());
    let cached = state
        .blame_cache
        .get(&cache_key)
        .and_then(|(cached_generation, data)| {
            (rev.is_some() || *cached_generation == state.generation).then(|| data.clone())
        });
    state.blame = match cached {
        Some(data) => state::BlameState {
            path: Some(path.clone()),
            rev: rev.clone(),
            data: Some(data),
            loading: false,
            error: None,
            generation: Some(state.generation),
        },
        None => state::BlameState {
            path: Some(path.clone()),
            rev: rev.clone(),
            loading: true,
            ..Default::default()
        },
    };
    state.push_view(ViewState::Blame {
        path,
        rev,
        selected_line: None,
        scroll: 0,
    });
    if state.blame.data.is_some() {
        state.resolve_blame_selection();
    }
    true
}

fn perform_blame_action(state: &mut GitWorkspaceState, action: render::BlameAction) -> bool {
    match action {
        render::BlameAction::OpenDiff => {
            let Some(line) = state.selected_blame_line().cloned() else {
                return false;
            };
            if line.uncommitted {
                let old = line
                    .previous
                    .as_ref()
                    .map(|previous| DiffSide::Rev(previous.commit.clone()))
                    .unwrap_or(DiffSide::Empty);
                state.push_view(ViewState::FileDiff {
                    pair: DiffPair {
                        old,
                        new: DiffSide::WorkTree,
                    },
                    path: line.path,
                    scroll: 0,
                });
            } else {
                let old = line
                    .previous
                    .as_ref()
                    .map(|previous| DiffSide::Rev(previous.commit.clone()))
                    .unwrap_or(DiffSide::Empty);
                state.push_view(ViewState::FileDiff {
                    pair: DiffPair {
                        old,
                        new: DiffSide::Rev(line.commit),
                    },
                    path: line.path,
                    scroll: 0,
                });
            }
            true
        }
        render::BlameAction::BlameParent => {
            let Some(previous) = state
                .selected_blame_line()
                .and_then(|line| line.previous.clone())
            else {
                return false;
            };
            open_blame(state, previous.path, Some(previous.commit))
        }
        render::BlameAction::OpenCommit => {
            let Some(oid) = state
                .selected_blame_line()
                .filter(|line| !line.uncommitted)
                .map(|line| line.commit.clone())
            else {
                return false;
            };
            if state
                .commit
                .detail
                .as_ref()
                .is_none_or(|detail| detail.commit.id != oid)
            {
                state.commit = state::CommitViewState::default();
                state.commit.loading = true;
            }
            state.push_view(ViewState::Commit {
                id: oid,
                selected_file: None,
                scroll: 0,
            });
            true
        }
        render::BlameAction::Back => state.back(),
    }
}

/// Push the File History view for `path`, resetting its query when the path
/// or repository generation changed.
fn open_file_history(state: &mut GitWorkspaceState, path: RepoPath) -> bool {
    let needs_query = state.history.path.as_ref() != Some(&path)
        || state.history.generation != Some(state.generation);
    if needs_query {
        state.history = state::HistoryState {
            path: Some(path.clone()),
            loading: true,
            ..Default::default()
        };
    }
    state.push_view(ViewState::History {
        path,
        selected: None,
        scroll: 0,
    });
    if state.history.generation == Some(state.generation) {
        state.resolve_history_selection();
    }
    true
}

fn perform_history_action(state: &mut GitWorkspaceState, action: render::HistoryAction) -> bool {
    match action {
        render::HistoryAction::OpenCommit => {
            let Some(entry) = state.selected_history_entry().cloned() else {
                return false;
            };
            let id = entry.commit.id;
            if state
                .commit
                .detail
                .as_ref()
                .is_none_or(|detail| detail.commit.id != id)
            {
                state.commit = state::CommitViewState::default();
                state.commit.loading = true;
            }
            state.push_view(ViewState::Commit {
                id,
                selected_file: None,
                scroll: 0,
            });
            true
        }
        render::HistoryAction::ViewFile => {
            let Some(entry) = state.selected_history_entry().cloned() else {
                return false;
            };
            state.push_view(ViewState::Blob {
                rev: entry.commit.id,
                path: entry.path,
                scroll: 0,
            });
            true
        }
        render::HistoryAction::Blame => {
            let Some(entry) = state.selected_history_entry().cloned() else {
                return false;
            };
            open_blame(state, entry.path, Some(entry.commit.id))
        }
        render::HistoryAction::Back => state.back(),
    }
}

/// Push the Branch Compare view for `base` vs `target`, resetting its query
/// when either ref or the repository generation changed.
fn open_branch_compare(state: &mut GitWorkspaceState, base: String, target: String) -> bool {
    let base = base.trim().to_string();
    let target = target.trim().to_string();
    if base.is_empty() || target.is_empty() {
        return false;
    }
    let needs_query = state.branch_compare.base.as_deref() != Some(base.as_str())
        || state.branch_compare.target.as_deref() != Some(target.as_str())
        || state.branch_compare.generation != Some(state.generation);
    if needs_query {
        state.branch_compare = state::BranchCompareState {
            base: Some(base.clone()),
            target: Some(target.clone()),
            loading: true,
            ..Default::default()
        };
    }
    let tab = if state
        .branch_compare
        .data
        .as_ref()
        .is_some_and(|data| data.merge_base.is_none())
    {
        state::CompareTab::Direct
    } else {
        state::CompareTab::MergeBase
    };
    state.push_view(ViewState::BranchCompare {
        base,
        target,
        tab,
        selected_file: None,
        selected_commit: None,
        scroll: 0,
    });
    if state.branch_compare.generation == Some(state.generation) {
        state.resolve_branch_compare_selection();
    }
    true
}

fn swap_branch_compare(state: &mut GitWorkspaceState) -> bool {
    let ViewState::BranchCompare {
        base, target, tab, ..
    } = &state.view
    else {
        return false;
    };
    let (base, target, tab) = (base.clone(), target.clone(), *tab);
    state.branch_compare = state::BranchCompareState {
        base: Some(target.clone()),
        target: Some(base.clone()),
        loading: true,
        ..Default::default()
    };
    state.view = ViewState::BranchCompare {
        base: target,
        target: base,
        tab,
        selected_file: None,
        selected_commit: None,
        scroll: 0,
    };
    true
}

fn set_branch_compare_tab(state: &mut GitWorkspaceState, next: state::CompareTab) -> bool {
    let ViewState::BranchCompare {
        tab,
        selected_file,
        selected_commit,
        scroll,
        ..
    } = &mut state.view
    else {
        return false;
    };
    if *tab == next {
        return false;
    }
    *tab = next;
    *scroll = 0;
    if next == state::CompareTab::Commits {
        *selected_file = None;
    } else {
        *selected_commit = None;
    }
    state.branch_compare.preview = state::DiffPreview::default();
    state.resolve_branch_compare_selection();
    true
}

fn perform_branch_compare_action(
    state: &mut GitWorkspaceState,
    action: render::BranchCompareAction,
) -> bool {
    match action {
        render::BranchCompareAction::OpenDiff => {
            let Some((pair, path, _)) = state.branch_compare_diff_target() else {
                return false;
            };
            state.push_view(ViewState::FileDiff {
                pair,
                path,
                scroll: 0,
            });
            true
        }
        render::BranchCompareAction::OpenCommit => {
            let Some(oid) = state
                .selected_branch_compare_commit()
                .map(|commit| commit.id.clone())
            else {
                return false;
            };
            if state
                .commit
                .detail
                .as_ref()
                .is_none_or(|detail| detail.commit.id != oid)
            {
                state.commit = state::CommitViewState::default();
                state.commit.loading = true;
            }
            state.push_view(ViewState::Commit {
                id: oid,
                selected_file: None,
                scroll: 0,
            });
            true
        }
        render::BranchCompareAction::Back => state.back(),
    }
}

fn perform_compare_action(state: &mut GitWorkspaceState, action: render::CompareAction) -> bool {
    match action {
        render::CompareAction::OpenDiff => {
            let Some((pair, path, _)) = state.compare_diff_target() else {
                return false;
            };
            state.push_view(ViewState::FileDiff {
                pair,
                path,
                scroll: 0,
            });
            true
        }
        render::CompareAction::Back => state.back(),
    }
}

fn open_session_changes_from_link(
    state: &mut GitWorkspaceState,
    link: &state::CommitAgentLink,
) -> bool {
    state.session = state::SessionChangesState::default();
    state.pending_session_block = link.block_id.clone();
    state.push_view(ViewState::SessionChanges {
        session_id: link.session_id.clone(),
        agent: link.agent.clone(),
        live: link.live,
        base_oid: None,
        worktree_path: link.worktree_path.clone(),
        selected: None,
        scroll: 0,
    });
    true
}

fn perform_session_action(state: &mut GitWorkspaceState, action: render::SessionAction) -> bool {
    match action {
        render::SessionAction::OpenDiff => {
            let Some((pair, path, _)) = state.session_diff_target() else {
                return false;
            };
            state.push_view(ViewState::FileDiff {
                pair,
                path,
                scroll: 0,
            });
            true
        }
        render::SessionAction::Back => state.back(),
    }
}

fn perform_banner_action(
    state: &mut GitWorkspaceState,
    writer: &ops::GitWriter,
    dialog_tx: &std::sync::mpsc::Sender<ops::DialogOutcome>,
    session: &str,
    action: render::BannerAction,
    now: Instant,
) -> bool {
    let Some(kind) = state.in_progress.kind else {
        return false;
    };
    if !kind.continue_available() {
        return false;
    }
    let job = match action {
        render::BannerAction::Continue => {
            if !state.in_progress.continue_enabled() {
                let message = match state.in_progress.conflicts {
                    Some(count) if count > 0 => format!(
                        "resolve {count} conflicted {} before continuing",
                        if count == 1 { "file" } else { "files" }
                    ),
                    _ => "conflict check is not ready yet".to_string(),
                };
                ops::show_notice(state, false, message, now);
                return true;
            }
            ops::DialogJob::ContinueOperation {
                repo: state.repo.clone(),
                kind,
            }
        }
        render::BannerAction::Abort => ops::DialogJob::AbortOperation {
            repo: state.repo.clone(),
            kind,
        },
        render::BannerAction::Skip => {
            let _ = ops::submit_write(
                state,
                writer,
                ops::WriteJob::SkipOperation {
                    repo: state.repo.clone(),
                    kind,
                },
                now,
            );
            return true;
        }
    };
    let _ = ops::start_dialog(state, dialog_tx, session, job, now);
    true
}

/// Entry point for `rex-explorer git-workspace`.
pub fn run(session: String, repo: &Path, options: OpenOptions<'_>) -> Result<()> {
    let OpenOptions {
        view,
        sha,
        file,
        side,
        worktree,
        branch,
        block,
    } = options;
    if session.trim().is_empty() {
        bail!("git-workspace requires --session");
    }
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        bail!("git-workspace requires a tty");
    }
    validate_worktree_options(view, worktree)?;
    let repo_ctx = discover(repo).context("discovering the repository")?;
    let initial = initial_view(view, sha, file, side, worktree.path, block)?;
    let mut state = GitWorkspaceState::with_view(repo_ctx, initial);
    if view == OpenView::SessionChanges {
        state.pending_session_block = block
            .map(str::trim)
            .filter(|block| !block.is_empty())
            .map(str::to_string);
    }
    if view == OpenView::Checkout {
        let branch = branch
            .map(str::trim)
            .filter(|branch| !branch.is_empty())
            .ok_or_else(|| anyhow::anyhow!("--view checkout requires --branch"))?;
        state.pending_checkout = Some(branch.to_string());
    }
    let mut pending_worktree: Option<PendingWorktreeAction> = match (worktree.path, worktree.action)
    {
        (Some(path), Some(OpenWorktreeAction::Remove)) => {
            Some(PendingWorktreeAction::Remove(path.to_path_buf()))
        }
        (None, Some(OpenWorktreeAction::New)) => Some(PendingWorktreeAction::New),
        _ => None,
    };
    if view == OpenView::FileDiff
        && let Some(path) = file
    {
        state.pending_file_diff = Some(state::PendingFileDiff {
            path: RepoPath::new(path)?,
            generation: state.generation,
        });
    }

    let rex: Arc<dyn layer::RexLayer> = Arc::new(layer::SystemRexLayer::new());
    let bounds_file = layer::bounds_path(&crate::data_dir());
    let saved = layer::load_bounds(&bounds_file);
    let mut layers = layer::LayerController::with_trace(
        saved.unwrap_or(layer::DEFAULT_BOUNDS),
        layer::DragTrace::from_env(),
    );
    let own_block = std::env::var("REX_BLOCK")
        .ok()
        .map(|b| b.trim().to_string())
        .filter(|b| !b.is_empty());
    let _runtime_files = RuntimeFilesGuard::new(own_block.as_deref());
    state.block_id = own_block.clone();
    // The opener writes the owner state with the window id before the pane
    // starts. Keep it if `find_own_layer` cannot resolve the layer yet, or
    // the sidebar's duplicate-open check loses the block.
    if let Some(block) = own_block.as_deref()
        && let Some(existing) = socket::read_state_for_block(block)
        && let Some(window_id) = existing.get("window_id").and_then(|value| value.as_str())
    {
        state.window_id = Some(window_id.to_string());
    }
    let (layer_tx, layer_rx) = std::sync::mpsc::channel::<layer::LayerEvent>();
    let _event_stream = match own_block.as_deref() {
        Some(block) => {
            if let Ok(view) = rex.session_view(&session)
                && let Some(own) = layer::find_own_layer(&view, block)
            {
                state.window_id = Some(own.window_id.clone());
                layers.set_initial_layer(own);
            }
            if let Ok((cols, rows)) = rex.block_size(&session, block) {
                layers.set_pane_cells(cols, rows);
            }
            rex.spawn_events(&session, block, layer_tx.clone())
        }
        None => None,
    };

    let worker = layer::LayerWorker::spawn(Arc::clone(&rex), session.clone());
    let writer = ops::GitWriter::spawn();
    let clipboard = ops::ClipboardWorker::spawn();
    let tab_worker = ops::TabWorker::spawn();
    let reader = ops::GitReader::spawn();
    let (dialog_tx, dialog_rx) = std::sync::mpsc::channel::<ops::DialogOutcome>();
    let mut last_stamp = Some(RepoStamp::compute(&state.repo.root));
    let mut last_stamp_check = Instant::now();
    let mut last_status_refresh = Instant::now();
    let mut requested_changes_gen: Option<u64> = None;
    let mut submitted_changes_gen: Option<u64> = None;
    let mut loaded_changes_gen: Option<u64> = None;
    let mut requested_diff: Option<DiffKey> = None;
    let mut submitted_diff: Option<DiffKey> = None;
    let mut loaded_diff: Option<DiffKey> = None;
    let mut submitted_graph: Option<(u64, usize)> = None;
    let mut submitted_commit: Option<(u64, Oid)> = None;
    let mut submitted_signature: Option<Oid> = None;
    let mut submitted_compare: Option<(u64, Oid, CompareTarget)> = None;
    let mut submitted_operation: Option<u64> = None;
    let mut submitted_amend: Option<u64> = None;
    let mut submitted_worktrees: Option<u64> = None;
    let mut submitted_history: Option<(u64, RepoPath, usize)> = None;
    let mut submitted_blob: Option<(u64, Oid, RepoPath)> = None;
    let mut submitted_branch_compare: Option<(u64, String, String, usize)> = None;
    let mut submitted_blame: Option<(u64, Option<Oid>, RepoPath)> = None;
    let mut blame_cancel: Option<CancelToken> = None;
    let mut submitted_stash: Option<(u64, usize)> = None;
    let mut submitted_reflog: Option<(u64, String, usize)> = None;
    let mut submitted_agent: Option<(u64, PathBuf)> = None;
    let mut submitted_session: Option<(u64, Option<String>, String)> = None;
    let mut submitted_session_diff: Option<(u64, Oid, RepoPath)> = None;
    let mut queued_navigates: Vec<socket::ControlMessage> = Vec::new();
    let mut last_needs_changes = false;
    let mut view_read_in_flight = false;
    let mut view_read_pending = false;

    let (control_tx, control_rx) = std::sync::mpsc::channel::<socket::ControlMessage>();
    let _control_server = match own_block.as_deref() {
        Some(block) => match socket::ControlServer::spawn(block, control_tx) {
            Ok(server) => Some(server),
            Err(error) => {
                eprintln!("git-workspace: cannot listen on control socket: {error}");
                state.notice = Some(format!("cannot listen on control socket: {error}"));
                None
            }
        },
        None => None,
    };

    let _mouse = crate::mouse::MouseMode::enable()?;
    let stop = Arc::new(AtomicBool::new(false));
    let (input_tx, input_rx) = std::sync::mpsc::channel::<crate::mouse::PanelInput>();
    let choice = crate::appearance::configured_choice();
    let mut appearance_probe = crate::appearance::AppearanceProbe::new(choice);
    let input_drain = crate::mouse::spawn_input_reader_with_drain(
        stop.clone(),
        input_tx,
        appearance_probe.pending_flag(),
    );
    let mut queued_inputs = std::collections::VecDeque::new();
    let mut theme = appearance_probe.theme();
    // SAFETY: the handler only stores to an atomic.
    unsafe {
        libc::signal(libc::SIGWINCH, on_resize as *const () as libc::sighandler_t);
        libc::signal(
            libc::SIGHUP,
            on_terminate as *const () as libc::sighandler_t,
        );
        libc::signal(
            libc::SIGTERM,
            on_terminate as *const () as libc::sighandler_t,
        );
    }
    RESIZED.store(false, Ordering::Relaxed);
    TERMINATE.store(false, Ordering::Relaxed);

    let mut out = std::io::stdout();
    let sync = crate::render::synchronized_output(true);
    if appearance_probe.begin_query(Instant::now()) {
        let _ = out.write_all(crate::appearance::QUERY_BACKGROUND);
        let _ = out.flush();
    }
    sync_state(own_block.as_deref(), &state);
    paint(&mut out, &state, sync, theme)?;

    'serve: loop {
        appearance_probe.poll_timeout(Instant::now());
        if TERMINATE.load(Ordering::Relaxed) {
            break 'serve;
        }
        // Process-free repository stamp tick: external changes bump the
        // generation; an unchanged repository costs no git process.
        if last_stamp_check.elapsed() >= Duration::from_secs(1) {
            last_stamp_check = Instant::now();
            let stamp = RepoStamp::compute(&state.repo.root);
            if Some(&stamp) != last_stamp.as_ref() {
                last_stamp = Some(stamp);
                state.worktrees.generation = None;
                state.bump_generation();
                last_status_refresh = Instant::now();
            }
        }
        // Bounded slow status refresh for work-tree edits, which are
        // invisible to the repository stamp. Only while visible and showing
        // a work-tree view; the git query still runs on the reader worker.
        if status_refresh_due(
            layers.is_visible(),
            view_needs_status(&state),
            last_status_refresh.elapsed(),
        ) {
            last_status_refresh = Instant::now();
            state.bump_generation();
        }
        let mut query_redraw = false;
        state.clear_pending_session_block_if_left();
        // Agent attribution/worktree cache: refresh per generation with a 2 s TTL.
        let agent_repo_id = ops::workspace_repo_id(&state.repo.root);
        let agent_key = (state.generation, agent_repo_id.clone());
        let agent_stale = state.agent.generation != Some(state.generation)
            || state.agent.repo_root.as_ref() != Some(&agent_repo_id)
            || state
                .agent
                .loaded_at
                .is_none_or(|loaded| loaded.elapsed() >= Duration::from_secs(2));
        if agent_stale
            && submitted_agent.as_ref() != Some(&agent_key)
            && reader.submit(ops::ReadJob::AgentSnapshot {
                generation: state.generation,
                repo_root: agent_repo_id.clone(),
            })
        {
            submitted_agent = Some(agent_key);
        }
        if let ViewState::SessionChanges {
            session_id,
            agent,
            worktree_path,
            live,
            base_oid,
            ..
        } = &state.view
        {
            let session_id = session_id.clone();
            let agent = agent.clone();
            let worktree_path = worktree_path.clone();
            let live = *live;
            let base_oid = base_oid.clone();
            let block_id = state.pending_session_block.clone();
            let needs_query = state.session.generation != Some(state.generation)
                || state.session.session_id.as_deref() != Some(session_id.as_str())
                || state.session.agent.as_deref() != Some(agent.as_str())
                || state.session.worktree_path.as_ref() != Some(&worktree_path)
                || state.session.base != base_oid;
            let key = (state.generation, block_id.clone(), session_id.clone());
            if needs_query && submitted_session.as_ref() != Some(&key) {
                state.session = state::SessionChangesState {
                    session_id: Some(session_id.clone()),
                    agent: Some(agent.clone()),
                    live,
                    worktree_path: Some(worktree_path.clone()),
                    base: base_oid.clone(),
                    loading: true,
                    generation: Some(state.generation),
                    ..Default::default()
                };
                if reader.submit(ops::ReadJob::SessionChanges {
                    generation: state.generation,
                    block_id: block_id.clone(),
                    session_id,
                    agent,
                    worktree_path,
                }) {
                    submitted_session = Some(key);
                }
                query_redraw = true;
            }
            if let (Some((_, path, _)), Some(base)) =
                (state.session_diff_target(), state.session.base.clone())
                && state.session.preview.path.as_ref() != Some(&path)
            {
                let key = (state.generation, base.clone(), path.clone());
                if submitted_session_diff.as_ref() != Some(&key)
                    && let Some(worktree) = state.session.worktree_path.clone()
                    && reader.submit(ops::ReadJob::SessionDiff {
                        generation: state.generation,
                        worktree_path: worktree,
                        base,
                        path,
                    })
                {
                    submitted_session_diff = Some(key);
                    state.session.preview.loading = true;
                    state.session.preview.error = None;
                }
            }
        }
        match &state.view {
            ViewState::Commit { id, .. } => reader.set_commit_target(Some(id.clone())),
            _ => {
                reader.set_commit_target(None);
                submitted_commit = None;
                submitted_signature = None;
            }
        }
        if matches!(state.view, ViewState::Commit { .. }) {
            let target_id = match &state.view {
                ViewState::Commit { id, .. } => Some(id.clone()),
                _ => None,
            };
            if let Some(target_id) = target_id {
                if state
                    .commit
                    .detail
                    .as_ref()
                    .is_some_and(|detail| detail.commit.id != target_id)
                {
                    state.commit = state::CommitViewState::default();
                    state.commit.loading = true;
                    query_redraw = true;
                }
                let loaded_same = state
                    .commit
                    .detail
                    .as_ref()
                    .is_some_and(|detail| detail.commit.id == target_id);
                if loaded_same {
                    if state.commit.generation != Some(state.generation) {
                        state.commit.generation = Some(state.generation);
                    }
                } else if state.commit.generation == Some(state.generation) {
                    // Failed for this generation; retry on the next bump.
                } else if let Some(cached) = state
                    .commit_cache
                    .get(&(state.repo.root.clone(), target_id.clone()))
                    .cloned()
                {
                    let refs = state
                        .graph
                        .refs
                        .iter()
                        .filter(|git_ref| git_ref.target == target_id)
                        .cloned()
                        .collect();
                    state.apply_commit_detail(cached, refs, state.generation);
                    query_redraw = true;
                } else if submitted_commit.as_ref() != Some(&(state.generation, target_id.clone()))
                {
                    let generation = state.generation;
                    if reader.submit(ops::ReadJob::CommitDetail {
                        generation,
                        repo: state.repo.clone(),
                        oid: target_id.clone(),
                    }) {
                        submitted_commit = Some((generation, target_id.clone()));
                        state.commit.loading = true;
                        state.commit.error = None;
                        query_redraw = true;
                    }
                }
                if !signature_cached(&state, &target_id)
                    && submitted_signature.as_ref() != Some(&target_id)
                {
                    let generation = state.generation;
                    if reader.submit(ops::ReadJob::CommitSignature {
                        generation,
                        repo: state.repo.clone(),
                        oid: target_id.clone(),
                    }) {
                        submitted_signature = Some(target_id.clone());
                        if state.commit.signature.oid.as_ref() != Some(&target_id) {
                            state.commit.signature = state::SignatureState::default();
                        }
                        state.commit.signature.oid = Some(target_id);
                        state.commit.signature.loading = true;
                        state.commit.signature.generation = None;
                        query_redraw = true;
                    }
                }
            }
        }
        if let ViewState::Compare { commit, target, .. } = &state.view {
            let commit = commit.clone();
            let target = *target;
            let key = (state.generation, commit.clone(), target);
            if state.compare.generation != Some(state.generation)
                && submitted_compare.as_ref() != Some(&key)
                && reader.submit(ops::ReadJob::Compare {
                    generation: state.generation,
                    repo: state.repo.clone(),
                    commit,
                    target,
                })
            {
                submitted_compare = Some(key);
                state.compare.loading = true;
                state.compare.error = None;
                query_redraw = true;
            }
        }
        if let ViewState::History { path, .. } = &state.view {
            let path = path.clone();
            let needs_reset = state.history.path.as_ref() != Some(&path)
                || state.history.generation != Some(state.generation);
            if needs_reset && !state.history.loading {
                state.history = state::HistoryState {
                    path: Some(path.clone()),
                    loading: true,
                    ..Default::default()
                };
                query_redraw = true;
            }
            if state.history.loading {
                let key = (state.generation, path.clone(), 0);
                if submitted_history.as_ref() != Some(&key)
                    && reader.submit(ops::ReadJob::FileHistory {
                        generation: state.generation,
                        repo: state.repo.clone(),
                        path: path.clone(),
                        page: 0,
                    })
                {
                    submitted_history = Some(key);
                    query_redraw = true;
                }
            } else if state.history.generation == Some(state.generation)
                && state.history.path.as_ref() == Some(&path)
                && state.history.has_more
                && !state.history.loading_more
                && state.history.error.is_none()
            {
                let scroll = match &state.view {
                    ViewState::History { scroll, .. } => *scroll,
                    _ => 0,
                };
                let near_end = list_near_end(
                    crate::viewer::terminal_size(),
                    render::history_list_height,
                    scroll,
                    state.history.entries.len(),
                );
                if near_end {
                    let page = state.history.page;
                    let key = (state.generation, path.clone(), page);
                    if submitted_history.as_ref() != Some(&key)
                        && reader.submit(ops::ReadJob::FileHistory {
                            generation: state.generation,
                            repo: state.repo.clone(),
                            path: path.clone(),
                            page,
                        })
                    {
                        submitted_history = Some(key);
                        state.history.loading_more = true;
                        query_redraw = true;
                    }
                }
            }
            if state.history.generation == Some(state.generation) && !state.history.loading {
                state.resolve_history_selection();
            }
        }
        if let ViewState::Blob { rev, path, .. } = &state.view {
            let rev = rev.clone();
            let path = path.clone();
            if state.blob.rev.as_ref() != Some(&rev) || state.blob.path.as_ref() != Some(&path) {
                if let Some(cached) = state
                    .blob_cache
                    .get(&(state.repo.root.clone(), rev.clone(), path.clone()))
                    .cloned()
                {
                    state.blob = state::BlobState {
                        rev: Some(rev.clone()),
                        path: Some(path.clone()),
                        data: Some(cached),
                        loading: false,
                        error: None,
                    };
                } else {
                    state.blob = state::BlobState {
                        rev: Some(rev.clone()),
                        path: Some(path.clone()),
                        data: None,
                        loading: true,
                        error: None,
                    };
                }
                query_redraw = true;
            }
            if state.blob.loading {
                let key = (state.generation, rev.clone(), path.clone());
                if submitted_blob.as_ref() != Some(&key)
                    && reader.submit(ops::ReadJob::Blob {
                        generation: state.generation,
                        repo: state.repo.clone(),
                        rev,
                        path,
                    })
                {
                    submitted_blob = Some(key);
                }
            }
        }
        if let ViewState::BranchCompare {
            base, target, tab, ..
        } = &state.view
        {
            let base = base.clone();
            let target = target.clone();
            let tab = *tab;
            let needs_reset = state.branch_compare.base.as_deref() != Some(base.as_str())
                || state.branch_compare.target.as_deref() != Some(target.as_str())
                || state.branch_compare.generation != Some(state.generation);
            if needs_reset && !state.branch_compare.loading {
                state.branch_compare = state::BranchCompareState {
                    base: Some(base.clone()),
                    target: Some(target.clone()),
                    loading: true,
                    ..Default::default()
                };
                query_redraw = true;
            }
            if state.branch_compare.loading {
                let key = (state.generation, base.clone(), target.clone(), 0);
                if submitted_branch_compare.as_ref() != Some(&key)
                    && reader.submit(ops::ReadJob::BranchCompare {
                        generation: state.generation,
                        repo: state.repo.clone(),
                        base: base.clone(),
                        target: target.clone(),
                        page: 0,
                        limit: COMPARE_PAGE_SIZE,
                    })
                {
                    submitted_branch_compare = Some(key);
                    query_redraw = true;
                }
            } else if tab == state::CompareTab::Commits
                && state.branch_compare.generation == Some(state.generation)
                && state.branch_compare.error.is_none()
                && !state.branch_compare.loading_more
            {
                let has_more = state
                    .branch_compare
                    .data
                    .as_ref()
                    .is_some_and(|data| data.target_only_has_more || data.base_only_has_more);
                if has_more {
                    let scroll = match &state.view {
                        ViewState::BranchCompare { scroll, .. } => *scroll,
                        _ => 0,
                    };
                    let total = state
                        .branch_compare
                        .data
                        .as_ref()
                        .map(|data| data.target_only.len() + data.base_only.len() + 2)
                        .unwrap_or(0);
                    let near_end = list_near_end(
                        crate::viewer::terminal_size(),
                        render::branch_compare_list_height,
                        scroll,
                        total,
                    );
                    if near_end {
                        let page = state.branch_compare.page;
                        let key = (state.generation, base.clone(), target.clone(), page);
                        if submitted_branch_compare.as_ref() != Some(&key)
                            && let Some((base_oid, target_oid)) = state
                                .branch_compare
                                .data
                                .as_ref()
                                .map(|data| (data.base.clone(), data.target.clone()))
                            && reader.submit(ops::ReadJob::BranchComparePage {
                                generation: state.generation,
                                repo: state.repo.clone(),
                                base: base.clone(),
                                target: target.clone(),
                                base_oid,
                                target_oid,
                                page,
                                limit: COMPARE_PAGE_SIZE,
                            })
                        {
                            submitted_branch_compare = Some(key);
                            state.branch_compare.loading_more = true;
                            query_redraw = true;
                        }
                    }
                }
            }
        }
        if drive_blame_query(&mut state, &reader, &mut submitted_blame, &mut blame_cancel) {
            query_redraw = true;
        }
        if let ViewState::Stash { index, sha, .. } = &state.view {
            let index = *index;
            let sha = sha.clone();
            let same_entry =
                state.stash.index == Some(index) && state.stash.sha.as_ref() == Some(&sha);
            let needs_reset = !same_entry || state.stash.generation != Some(state.generation);
            if needs_reset && (!state.stash.loading || !same_entry) {
                state.stash = state::StashState {
                    index: Some(index),
                    sha: Some(sha),
                    loading: true,
                    ..Default::default()
                };
                query_redraw = true;
            }
            if state.stash.loading {
                let key = (state.generation, index);
                if submitted_stash != Some(key)
                    && reader.submit(ops::ReadJob::StashDetail {
                        generation: state.generation,
                        repo: state.repo.clone(),
                        index,
                    })
                {
                    submitted_stash = Some(key);
                    query_redraw = true;
                }
            }
            if state.stash.generation == Some(state.generation) && !state.stash.loading {
                state.resolve_stash_selection();
            }
        }
        if state.in_progress.generation != Some(state.generation)
            && submitted_operation != Some(state.generation)
            && reader.submit(ops::ReadJob::OperationStatus {
                generation: state.generation,
                repo: state.repo.clone(),
            })
        {
            submitted_operation = Some(state.generation);
            state.in_progress.loading = true;
        }
        let needs_amend = matches!(
            state.view,
            ViewState::Changes { .. } | ViewState::Commit { .. }
        );
        if needs_amend
            && state.amend.generation != Some(state.generation)
            && submitted_amend != Some(state.generation)
            && reader.submit(ops::ReadJob::AmendStatus {
                generation: state.generation,
                repo: state.repo.clone(),
            })
        {
            submitted_amend = Some(state.generation);
            query_redraw = true;
        }
        let needs_worktrees = match &state.view {
            ViewState::Worktrees { .. } => state.worktrees.generation != Some(state.generation),
            ViewState::Changes { .. } => state.worktrees.generation.is_none(),
            _ => false,
        };
        if needs_worktrees
            && submitted_worktrees != Some(state.generation)
            && reader.submit(ops::ReadJob::Worktrees {
                generation: state.generation,
                repo: state.repo.clone(),
            })
        {
            submitted_worktrees = Some(state.generation);
            state.worktrees.loading = state.worktrees.rows.is_empty();
            state.worktrees.error = None;
            query_redraw = true;
        }
        if let ViewState::Reflog { ref_name, .. } = &state.view {
            let ref_name = ref_name.clone();
            let active_key_matches =
                submitted_reflog
                    .as_ref()
                    .is_some_and(|(generation, submitted_ref, skip)| {
                        *generation == state.generation && submitted_ref == &ref_name && *skip == 0
                    });
            let needs_reset = state.reflog.ref_name.as_deref() != Some(ref_name.as_str())
                || state.reflog.generation != Some(state.generation);
            if needs_reset && !active_key_matches {
                let pending_selection =
                    if state.reflog.ref_name.as_deref() == Some(ref_name.as_str()) {
                        state
                            .capture_reflog_selection()
                            .or_else(|| state.reflog.pending_selection.clone())
                    } else {
                        None
                    };
                state.reflog = state::ReflogState {
                    ref_name: Some(ref_name.clone()),
                    loading: true,
                    pending_selection,
                    ..Default::default()
                };
                query_redraw = true;
            }
            if state.reflog.ref_name.as_deref() == Some(ref_name.as_str()) && state.reflog.loading {
                let key = (state.generation, ref_name.clone(), 0);
                if submitted_reflog.as_ref() != Some(&key)
                    && reader.submit(ops::ReadJob::ReflogPage {
                        generation: state.generation,
                        repo: state.repo.clone(),
                        ref_name: ref_name.clone(),
                        skip: 0,
                        limit: REFLOG_PAGE_SIZE,
                    })
                {
                    submitted_reflog = Some(key);
                    query_redraw = true;
                }
            } else if state.reflog.ref_name.as_deref() == Some(ref_name.as_str())
                && state.reflog.generation == Some(state.generation)
                && state.reflog.has_more
                && !state.reflog.loading_more
                && state.reflog.error.is_none()
            {
                let scroll = match &state.view {
                    ViewState::Reflog { scroll, .. } => *scroll,
                    _ => 0,
                };
                let near_end = state.reflog.retry_load_more
                    || list_near_end(
                        crate::viewer::terminal_size(),
                        render::reflog_list_height,
                        scroll,
                        state.reflog.entries.len(),
                    );
                if near_end {
                    let skip = state.reflog.entries.len();
                    let key = (state.generation, ref_name.clone(), skip);
                    if submitted_reflog.as_ref() != Some(&key)
                        && !state.reflog.answered_pages.contains(&skip)
                        && reader.submit(ops::ReadJob::ReflogPage {
                            generation: state.generation,
                            repo: state.repo.clone(),
                            ref_name: ref_name.clone(),
                            skip,
                            limit: REFLOG_PAGE_SIZE,
                        })
                    {
                        submitted_reflog = Some(key);
                        state.reflog.loading_more = true;
                        state.reflog.retry_load_more = false;
                        query_redraw = true;
                    }
                }
            }
            if state.reflog.generation == Some(state.generation)
                && state.reflog.ref_name.as_deref() == Some(ref_name.as_str())
                && !state.reflog.loading
            {
                state.resolve_reflog_selection();
            }
        }
        cancel_graph_when_hidden(&mut state, &mut submitted_graph);
        if matches!(state.view, ViewState::Graph { .. }) {
            sync_graph_generation(&mut state);
        }
        if matches!(state.view, ViewState::Graph { .. })
            && submitted_graph.is_some_and(|(generation, _)| generation != state.generation)
        {
            if let Some(token) = state.graph.cancel.take() {
                token.cancel();
            }
            submitted_graph = None;
        }
        if matches!(state.view, ViewState::Graph { .. }) && submitted_graph.is_none() {
            let search_pending = state
                .graph_search
                .as_ref()
                .is_some_and(|search| search.pending);
            let want_skip = graph_want_skip(&state, crate::viewer::terminal_size());
            if let Some(skip) = want_skip {
                let limit = if skip > 0 && search_pending {
                    2000usize.saturating_sub(state.graph.commits.len()).min(200)
                } else {
                    200
                };
                let generation = state.generation;
                let filter = state.graph.filter.clone();
                let cancel = CancelToken::new();
                if reader.submit(ops::ReadJob::GraphPage {
                    generation,
                    repo: state.repo.clone(),
                    skip,
                    limit,
                    filter,
                    cancel: cancel.clone(),
                }) {
                    state.graph.cancel = Some(cancel);
                    state.graph.cancelled = false;
                    state.graph.hidden_cancel = false;
                    state.graph.retry_load_more = false;
                    if skip == 0 {
                        state.graph.loading = true;
                        state.graph.paused = false;
                        state.graph.paused_at = None;
                        state.graph.error = None;
                    } else {
                        state.graph.loading_more = true;
                    }
                    submitted_graph = Some((generation, skip));
                    query_redraw = true;
                }
            }
        }
        let needs_changes = changes_view_needs_query(&state);
        if needs_changes && !last_needs_changes {
            requested_changes_gen = None;
            loaded_changes_gen = None;
        }
        last_needs_changes = needs_changes;
        // Desired changes query for the current generation/view.
        if needs_changes && requested_changes_gen != Some(state.generation) {
            requested_changes_gen = Some(state.generation);
            state.changes.loading = true;
            state.changes.error = None;
            query_redraw = true;
        }
        // Desired diff target (preview or File Diff).
        let desired_diff = current_diff_target(&state);
        let desired_key = desired_diff.as_ref().map(|(key, _)| key.clone());
        if desired_key != requested_diff {
            let previous_diff = std::mem::replace(&mut requested_diff, desired_key);
            if let Some(key) = &requested_diff {
                begin_diff_request(&mut state, previous_diff.as_ref(), key);
                query_redraw = true;
            } else {
                if state.changes.preview.loading
                    || state.changes.preview.file.is_some()
                    || state.changes.preview.error.is_some()
                {
                    state.changes.preview = state::DiffPreview::default();
                    query_redraw = true;
                }
                if state.commit.preview.loading
                    || state.commit.preview.file.is_some()
                    || state.commit.preview.error.is_some()
                {
                    state.commit.preview = state::DiffPreview::default();
                    query_redraw = true;
                }
            }
        }
        // Submit the changes query (at most one in flight).
        if needs_changes
            && requested_changes_gen.is_some()
            && submitted_changes_gen.is_none()
            && loaded_changes_gen != requested_changes_gen
        {
            let generation = state.generation;
            if reader.submit(ops::ReadJob::Changes {
                generation,
                repo: state.repo.clone(),
            }) {
                submitted_changes_gen = Some(generation);
            }
        }
        // Submit the diff query (at most one in flight).
        if let Some((key, job)) = desired_diff
            && submitted_diff.is_none()
            && loaded_diff.as_ref() != Some(&key)
            && reader.submit(job)
        {
            submitted_diff = Some(key);
        }
        while let Some(result) = reader.try_recv() {
            match result {
                ops::ReadResult::Changes {
                    generation,
                    repo_root,
                    result,
                } => {
                    if submitted_changes_gen == Some(generation) {
                        submitted_changes_gen = None;
                    }
                    if apply_changes_result(&mut state, generation, &repo_root, result) {
                        loaded_changes_gen = Some(generation);
                        state.resolve_pending_file_diff(Instant::now());
                        query_redraw = true;
                    }
                }
                ops::ReadResult::GraphPage {
                    generation,
                    repo_root,
                    skip,
                    result,
                } => {
                    if apply_graph_page_result(
                        &mut state,
                        &mut submitted_graph,
                        generation,
                        &repo_root,
                        skip,
                        result,
                    ) {
                        query_redraw = true;
                    }
                }
                ops::ReadResult::ReflogPage {
                    generation,
                    repo_root,
                    ref_name,
                    skip,
                    result,
                } => {
                    if submitted_reflog.as_ref() == Some(&(generation, ref_name.clone(), skip)) {
                        submitted_reflog = None;
                    }
                    if generation != state.generation || repo_root != state.repo.root {
                        continue;
                    }
                    if !matches!(
                        &state.view,
                        ViewState::Reflog { ref_name: current, .. } if current == &ref_name
                    ) || state.reflog.ref_name.as_deref() != Some(ref_name.as_str())
                    {
                        continue;
                    }
                    match result {
                        Ok(page) => {
                            if apply_reflog_page(&mut state, generation, skip, page) {
                                state.bump_generation();
                            }
                            query_redraw = true;
                        }
                        Err(error) => {
                            if skip == 0 {
                                state.reflog.loading = false;
                                state.reflog.generation = Some(generation);
                            } else {
                                state.reflog.loading_more = false;
                            }
                            state.reflog.error = Some(error);
                            query_redraw = true;
                        }
                    }
                }
                ops::ReadResult::Worktrees {
                    generation,
                    repo_root,
                    result,
                } => {
                    if submitted_worktrees == Some(generation) {
                        submitted_worktrees = None;
                    }
                    if generation != state.generation || repo_root != state.repo.root {
                        continue;
                    }
                    match result {
                        Ok(rows) => {
                            state.worktrees.rows = rows;
                            state.worktrees.loading = false;
                            state.worktrees.error = None;
                            state.worktrees.generation = Some(generation);
                            state.resolve_worktree_selection();
                            let (rows, _) = crate::viewer::terminal_size().unwrap_or((24, 80));
                            state.reveal_selected_worktree(render::worktrees_list_height(rows));
                            query_redraw = true;
                        }
                        Err(error) => {
                            state.worktrees.loading = false;
                            state.worktrees.error = Some(error);
                            state.worktrees.generation = Some(generation);
                            if matches!(pending_worktree, Some(PendingWorktreeAction::Remove(_))) {
                                pending_worktree = None;
                            }
                            query_redraw = true;
                        }
                    }
                }
                ops::ReadResult::CommitDetail {
                    generation,
                    repo_root,
                    oid,
                    result,
                } => {
                    if submitted_commit.as_ref() == Some(&(generation, oid.clone())) {
                        submitted_commit = None;
                    }
                    if generation != state.generation || repo_root != state.repo.root {
                        continue;
                    }
                    if !matches!(&state.view, ViewState::Commit { id, .. } if id == &oid) {
                        continue;
                    }
                    match result {
                        Ok((detail, refs)) => {
                            state.apply_commit_detail(detail, refs, generation);
                            query_redraw = true;
                        }
                        Err(error) => {
                            state.commit.loading = false;
                            state.commit.error = Some(error);
                            state.commit.generation = Some(generation);
                            query_redraw = true;
                        }
                    }
                }
                ops::ReadResult::CommitSignature {
                    generation: _generation,
                    repo_root,
                    oid,
                    result,
                } => {
                    if submitted_signature.as_ref() == Some(&oid) {
                        submitted_signature = None;
                    }
                    if repo_root != state.repo.root {
                        continue;
                    }
                    if !matches!(&state.view, ViewState::Commit { id, .. } if id == &oid) {
                        continue;
                    }
                    state.commit.signature = state::SignatureState {
                        oid: Some(oid),
                        loading: false,
                        status: Some(result),
                        generation: Some(state.generation),
                    };
                    query_redraw = true;
                }
                ops::ReadResult::AmendStatus {
                    generation,
                    repo_root,
                    result,
                } => {
                    if submitted_amend == Some(generation) {
                        submitted_amend = None;
                    }
                    if generation != state.generation || repo_root != state.repo.root {
                        continue;
                    }
                    state.amend = state::AmendState {
                        generation: Some(generation),
                        info: result.unwrap_or(None),
                    };
                    query_redraw = true;
                }
                ops::ReadResult::OperationStatus {
                    generation,
                    repo_root,
                    result,
                } => {
                    if submitted_operation == Some(generation) {
                        submitted_operation = None;
                    }
                    if generation != state.generation || repo_root != state.repo.root {
                        continue;
                    }
                    match result {
                        Ok((kind, conflicts, empty)) => {
                            state.in_progress = state::InProgressState {
                                kind,
                                conflicts,
                                empty,
                                generation: Some(generation),
                                loading: false,
                            };
                        }
                        Err(error) => {
                            state.in_progress.loading = false;
                            state.in_progress.generation = Some(generation);
                            ops::show_notice(&mut state, false, error, Instant::now());
                        }
                    }
                    query_redraw = true;
                }
                ops::ReadResult::Compare {
                    generation,
                    repo_root,
                    commit,
                    target,
                    result,
                } => {
                    if submitted_compare.as_ref() == Some(&(generation, commit.clone(), target)) {
                        submitted_compare = None;
                    }
                    if generation != state.generation || repo_root != state.repo.root {
                        continue;
                    }
                    let matches_view = matches!(
                        &state.view,
                        ViewState::Compare { commit: view_commit, target: view_target, .. }
                            if view_commit == &commit && view_target == &target
                    );
                    if !matches_view {
                        continue;
                    }
                    match result {
                        Ok((files, pair)) => {
                            state.compare.files = Some(files);
                            state.compare.pair = Some(pair);
                            state.compare.loading = false;
                            state.compare.error = None;
                            state.compare.generation = Some(generation);
                            state.compare.preview = state::DiffPreview::default();
                            state.resolve_compare_selection();
                            query_redraw = true;
                        }
                        Err(error) => {
                            state.compare.loading = false;
                            state.compare.error = Some(error);
                            state.compare.generation = Some(generation);
                            query_redraw = true;
                        }
                    }
                }
                ops::ReadResult::AgentSnapshot {
                    generation,
                    repo_root,
                    commits,
                    worktrees,
                } => {
                    if submitted_agent
                        .as_ref()
                        .is_some_and(|(g, root)| *g == generation && root == &repo_root)
                    {
                        submitted_agent = None;
                    }
                    if generation != state.generation
                        || repo_root != ops::workspace_repo_id(&state.repo.root)
                    {
                        continue;
                    }
                    state.agent = state::AgentUiState {
                        repo_root: Some(repo_root),
                        generation: Some(generation),
                        loaded_at: Some(Instant::now()),
                        commits,
                        worktrees,
                    };
                    query_redraw = true;
                }
                ops::ReadResult::SessionChanges {
                    generation,
                    block_id,
                    result,
                } => {
                    if submitted_session
                        .as_ref()
                        .is_some_and(|(g, block, _)| *g == generation && block == &block_id)
                    {
                        submitted_session = None;
                    }
                    if generation != state.generation {
                        continue;
                    }
                    if !matches!(&state.view, ViewState::SessionChanges { .. }) {
                        continue;
                    }
                    match result {
                        Ok(data) => {
                            state.session.session_id = Some(data.session_id.clone());
                            state.session.agent = Some(data.agent.clone());
                            state.session.live = data.live;
                            state.session.worktree_path = Some(data.worktree_path.clone());
                            state.session.base = data.base.clone();
                            state.session.from_first_commit = data.from_first_commit;
                            state.session.no_tracked = data.no_tracked;
                            state.session.files = Some(data.files);
                            state.session.pair = data.pair;
                            state.session.loading = false;
                            state.session.error = None;
                            state.session.generation = Some(generation);
                            state.session.preview = state::DiffPreview::default();
                            if let ViewState::SessionChanges {
                                session_id,
                                agent,
                                live,
                                base_oid,
                                worktree_path,
                                ..
                            } = &mut state.view
                            {
                                *session_id = data.session_id;
                                *agent = data.agent;
                                *live = data.live;
                                *base_oid = data.base;
                                *worktree_path = data.worktree_path;
                            }
                            state.resolve_session_selection();
                            query_redraw = true;
                        }
                        Err(error) => {
                            state.session.loading = false;
                            state.session.error = Some(error);
                            state.session.generation = Some(generation);
                            query_redraw = true;
                        }
                    }
                }
                ops::ReadResult::SessionDiff {
                    generation,
                    worktree_path,
                    base,
                    path,
                    result,
                } => {
                    if submitted_session_diff
                        .as_ref()
                        .is_some_and(|(g, b, p)| *g == generation && b == &base && p == &path)
                    {
                        submitted_session_diff = None;
                    }
                    if generation != state.generation {
                        continue;
                    }
                    if state.session.base.as_ref() != Some(&base) {
                        continue;
                    }
                    if !matches!(&state.view, ViewState::SessionChanges { .. }) {
                        continue;
                    }
                    if state.session.worktree_path.as_ref() != Some(&worktree_path) {
                        continue;
                    }
                    if state
                        .session_diff_target()
                        .is_none_or(|(_, target_path, _)| target_path != path)
                    {
                        continue;
                    }
                    state.session.preview.loading = false;
                    state.session.preview.side = None;
                    state.session.preview.path = Some(path);
                    match result {
                        Ok(load) => {
                            state.session.preview.file = load.file;
                            state.session.preview.error = None;
                        }
                        Err(error) => state.session.preview.error = Some(error),
                    }
                    query_redraw = true;
                }
                ops::ReadResult::Blame {
                    generation,
                    repo_root,
                    path,
                    rev,
                    result,
                } => {
                    if submitted_blame
                        .as_ref()
                        .is_some_and(|(g, r, p)| *g == generation && r == &rev && p == &path)
                    {
                        submitted_blame = None;
                        blame_cancel = None;
                    }
                    if generation != state.generation || repo_root != state.repo.root {
                        continue;
                    }
                    if !matches!(&state.view, ViewState::Blame { path: view_path, rev: view_rev, .. }
                        if view_path == &path && view_rev == &rev)
                    {
                        continue;
                    }
                    match result {
                        Ok(data) => {
                            state.blame_cache.insert(
                                (state.repo.root.clone(), rev.clone(), path.clone()),
                                (generation, data.clone()),
                            );
                            state.blame = state::BlameState {
                                path: Some(path),
                                rev,
                                data: Some(data),
                                loading: false,
                                error: None,
                                generation: Some(generation),
                            };
                            state.resolve_blame_selection();
                            let (rows, _) = crate::viewer::terminal_size().unwrap_or((24, 80));
                            state.reveal_selected_blame(render::blame_list_height(rows));
                        }
                        Err(error) => {
                            state.blame.loading = false;
                            state.blame.generation = Some(generation);
                            state.blame.error = Some(error);
                        }
                    }
                    query_redraw = true;
                }
                ops::ReadResult::StashDetail {
                    generation,
                    repo_root,
                    index,
                    result,
                } => {
                    if submitted_stash == Some((generation, index)) {
                        submitted_stash = None;
                    }
                    if generation != state.generation || repo_root != state.repo.root {
                        continue;
                    }
                    let expected_sha = match &state.view {
                        ViewState::Stash {
                            index: view_index,
                            sha,
                            ..
                        } if *view_index == index => Some(sha.clone()),
                        _ => None,
                    };
                    let Some(expected_sha) = expected_sha else {
                        continue;
                    };
                    match result {
                        Ok(detail) => {
                            state.stash.index = Some(index);
                            state.stash.sha = Some(expected_sha.clone());
                            if detail.sha != expected_sha {
                                state.stash.loading = false;
                                state.stash.generation = Some(generation);
                                state.stash.error = Some("stash list changed — back".to_string());
                            } else {
                                state.stash.detail = Some(detail);
                                state.stash.loading = false;
                                state.stash.error = None;
                                state.stash.generation = Some(generation);
                                state.stash.preview = state::DiffPreview::default();
                                state.resolve_stash_selection();
                            }
                            query_redraw = true;
                        }
                        Err(error) => {
                            state.stash.loading = false;
                            state.stash.generation = Some(generation);
                            state.stash.error = Some(error);
                            query_redraw = true;
                        }
                    }
                }
                ops::ReadResult::BranchCompare {
                    generation,
                    repo_root,
                    base,
                    target,
                    page,
                    result,
                } => {
                    if submitted_branch_compare
                        .as_ref()
                        .is_some_and(|(g, b, t, p)| {
                            *g == generation && b == &base && t == &target && *p == page
                        })
                    {
                        submitted_branch_compare = None;
                    }
                    if apply_branch_compare_result(
                        &mut state, generation, &repo_root, &base, &target, page, result,
                    ) {
                        query_redraw = true;
                    }
                }
                ops::ReadResult::BranchComparePage {
                    generation,
                    repo_root,
                    base,
                    target,
                    page,
                    result,
                } => {
                    if submitted_branch_compare
                        .as_ref()
                        .is_some_and(|(g, b, t, p)| {
                            *g == generation && b == &base && t == &target && *p == page
                        })
                    {
                        submitted_branch_compare = None;
                    }
                    if apply_branch_compare_page_result(
                        &mut state, generation, &repo_root, &base, &target, page, result,
                    ) {
                        query_redraw = true;
                    }
                }
                ops::ReadResult::FileHistory {
                    generation,
                    repo_root,
                    path,
                    page,
                    result,
                } => {
                    if submitted_history
                        .as_ref()
                        .is_some_and(|(g, p, pg)| *g == generation && p == &path && *pg == page)
                    {
                        submitted_history = None;
                    }
                    if apply_file_history_result(
                        &mut state, generation, &repo_root, &path, page, result,
                    ) {
                        query_redraw = true;
                    }
                }
                ops::ReadResult::Blob {
                    generation,
                    repo_root,
                    rev,
                    path,
                    result,
                } => {
                    if submitted_blob
                        .as_ref()
                        .is_some_and(|(g, r, p)| *g == generation && r == &rev && p == &path)
                    {
                        submitted_blob = None;
                    }
                    if generation != state.generation || repo_root != state.repo.root {
                        continue;
                    }
                    if !matches!(&state.view, ViewState::Blob { rev: view_rev, path: view_path, .. }
                        if view_rev == &rev && view_path == &path)
                    {
                        continue;
                    }
                    match result {
                        Ok(blob) => {
                            state.blob_cache.insert(
                                (state.repo.root.clone(), rev.clone(), path.clone()),
                                blob.clone(),
                            );
                            state.blob.data = Some(blob);
                            state.blob.loading = false;
                            state.blob.error = None;
                        }
                        Err(error) => {
                            state.blob.loading = false;
                            state.blob.error = Some(error);
                        }
                    }
                    query_redraw = true;
                }
                ops::ReadResult::Diff {
                    generation,
                    repo_root,
                    pair,
                    path,
                    old_path,
                    side,
                    result,
                } => {
                    if submitted_diff.as_ref().is_some_and(|key| {
                        key.generation == generation
                            && key.pair == pair
                            && key.path == path
                            && key.old_path == old_path
                            && key.side == side
                    }) {
                        submitted_diff = None;
                    }
                    let Some(key) = requested_diff.clone() else {
                        continue;
                    };
                    if key.generation != generation
                        || key.pair != pair
                        || key.path != path
                        || key.old_path != old_path
                        || key.side != side
                    {
                        continue; // stale result dropped
                    }
                    if apply_diff_result(
                        &mut state, generation, &repo_root, &pair, &path, key.owner, result,
                    ) {
                        if key.owner == DiffOwner::FileDiff {
                            let (rows, _) = crate::viewer::terminal_size().unwrap_or((24, 80));
                            reveal_file_diff_cursor(
                                &mut state,
                                render::file_diff_line_height(rows),
                            );
                        }
                        loaded_diff = Some(key);
                        query_redraw = true;
                    }
                }
            }
        }
        if let Some(branch) = state.pending_checkout.clone()
            && !state.op.dialog_open
            && !state.op.running
        {
            state.pending_checkout = None;
            let now = Instant::now();
            if !refuse_in_progress_action(&mut state, now) {
                let job = ops::DialogJob::CheckoutBranch {
                    repo: state.repo.clone(),
                    branch,
                };
                let _ = ops::start_dialog(&mut state, &dialog_tx, &session, job, now);
            }
            query_redraw = true;
        }
        if let Some(action) = state.pending_branch_action.clone()
            && !state.op.dialog_open
            && !state.op.running
        {
            state.pending_branch_action = None;
            let now = Instant::now();
            let job = ops::dialog_job_for_branch_action(state.repo.clone(), action);
            let _ = ops::start_dialog(&mut state, &dialog_tx, &session, job, now);
            query_redraw = true;
        }
        if !matches!(state.view, ViewState::Stash { .. }) {
            state.pending_stash_action = None;
        }
        if let Some(pending) = state.pending_stash_action.clone()
            && !state.op.dialog_open
            && !state.op.running
        {
            state.pending_stash_action = None;
            let job = ops::dialog_job_for_stash_action(
                state.repo.clone(),
                pending.index,
                pending.sha,
                pending.action,
            );
            let _ = ops::start_dialog(&mut state, &dialog_tx, &session, job, Instant::now());
            query_redraw = true;
        }
        if let Some(pending) = state.pending_tag_action.clone()
            && !state.op.dialog_open
            && !state.op.running
        {
            state.pending_tag_action = None;
            let job = ops::DialogJob::TagAction {
                repo: state.repo.clone(),
                name: pending.name,
                target: pending.target,
                action: pending.action,
            };
            let _ = ops::start_dialog(&mut state, &dialog_tx, &session, job, Instant::now());
            query_redraw = true;
        }
        clear_pending_worktree_outside_worktrees(&state, &mut pending_worktree);
        if !state.op.dialog_open
            && !state.op.running
            && matches!(state.view, ViewState::Worktrees { .. })
        {
            match pending_worktree.clone() {
                Some(PendingWorktreeAction::New) => {
                    pending_worktree = None;
                    let job = ops::DialogJob::NewWorktree {
                        repo: state.repo.clone(),
                    };
                    let _ =
                        ops::start_dialog(&mut state, &dialog_tx, &session, job, Instant::now());
                    query_redraw = true;
                }
                Some(PendingWorktreeAction::Remove(path))
                    if state.worktrees.generation == Some(state.generation) =>
                {
                    if let Some(row) = state
                        .worktrees
                        .rows
                        .iter()
                        .find(|row| row.path == path)
                        .cloned()
                    {
                        pending_worktree = None;
                        if let ViewState::Worktrees { selected, .. } = &mut state.view {
                            *selected = Some(row.path.clone());
                        }
                        let now = Instant::now();
                        if row.is_current || same_repo_path(&row.path, &state.repo.root) {
                            ops::show_notice(
                                &mut state,
                                false,
                                format!(
                                    "refusing to remove the current worktree: {}",
                                    row.path.display()
                                ),
                                now,
                            );
                        } else if !render::worktree_removable(&row) {
                            ops::show_notice(
                                &mut state,
                                false,
                                format!("worktree cannot be removed: {}", row.path.display()),
                                now,
                            );
                        } else {
                            let job = ops::DialogJob::RemoveWorktree {
                                repo: state.repo.clone(),
                                path: row.path.clone(),
                                name: row.name.clone(),
                                branch: row.branch.clone(),
                            };
                            let _ = ops::start_dialog(&mut state, &dialog_tx, &session, job, now);
                        }
                        query_redraw = true;
                    } else if state.worktrees.error.is_none() {
                        pending_worktree = None;
                        ops::show_notice(
                            &mut state,
                            false,
                            format!("worktree not found: {}", path.display()),
                            Instant::now(),
                        );
                        query_redraw = true;
                    }
                }
                _ => {}
            }
        }
        if query_redraw {
            sync_state(own_block.as_deref(), &state);
            paint(&mut out, &state, sync, theme)?;
        }
        loop {
            match layer_rx.try_recv() {
                Ok(layer::LayerEvent::SessionViewChanged) => {
                    if own_block.is_some() {
                        if view_read_in_flight {
                            view_read_pending = true;
                        } else {
                            view_read_in_flight = true;
                            worker.submit(layer::LayerJob::ReadView);
                        }
                    }
                }
                Ok(layer::LayerEvent::BlockClosed) => {
                    break 'serve;
                }
                Ok(layer::LayerEvent::ResizeFinished(result)) => {
                    // Only a move still in flight belongs to the old frame.
                    // If the drag already ended, buffered inputs are current
                    // and must not be drained.
                    let mut end_reason = None;
                    if layers.resize_in_flight() {
                        // The move landed: discard every motion event already
                        // read or buffered on the tty (they may be in the old
                        // coordinate frame), keep a release, queue all other
                        // inputs in order, then adopt the landed origin.
                        let mut drained = input_drain.drain_and_pause();
                        let (buffered, drained_end) =
                            drain_resize_inputs(&input_rx, &mut queued_inputs);
                        drained += buffered;
                        end_reason = drained_end;
                        input_drain.resume();
                        layers.trace_drain(drained);
                    }
                    match result {
                        Ok(()) => layers.finish_resize(),
                        Err(error) => {
                            if layers.fail_resize() {
                                ops::show_notice(
                                    &mut state,
                                    false,
                                    format!("move layer failed: {error}"),
                                    Instant::now(),
                                );
                                sync_state(own_block.as_deref(), &state);
                                paint(&mut out, &state, sync, theme)?;
                            }
                        }
                    }
                    if let Some(reason) = end_reason {
                        layers.trace_mouse_event("release", None);
                        layers.drag_end(reason);
                    }
                }
                Ok(layer::LayerEvent::StreamEnded) => {}
                Err(_) => break,
            }
        }
        while let Some(result) = worker.try_recv() {
            match result {
                layer::LayerJobResult::View(Ok(view)) => {
                    view_read_in_flight = false;
                    if let Some(block) = own_block.as_deref() {
                        let own = layer::find_own_layer(&view, block);
                        if let Some(own) = &own {
                            state.window_id = Some(own.window_id.clone());
                        }
                        layers.on_view_changed(own, Instant::now());
                        paint(&mut out, &state, sync, theme)?;
                    }
                    if view_read_pending {
                        view_read_pending = false;
                        view_read_in_flight = true;
                        worker.submit(layer::LayerJob::ReadView);
                    }
                }
                layer::LayerJobResult::View(Err(error)) => {
                    view_read_in_flight = false;
                    eprintln!("git-workspace: {error}");
                    if view_read_pending {
                        view_read_pending = false;
                        view_read_in_flight = true;
                        worker.submit(layer::LayerJob::ReadView);
                    }
                }
                layer::LayerJobResult::PaneSize(Ok((cols, rows))) => {
                    layers.set_pane_cells(cols, rows);
                }
                layer::LayerJobResult::PaneSize(Err(error)) => {
                    eprintln!("git-workspace: {error}");
                }
                layer::LayerJobResult::Minimize(result) => {
                    if let Err(error) = result {
                        eprintln!("git-workspace: {error}");
                    }
                }
                layer::LayerJobResult::ToggleMaximize {
                    result,
                    bounds,
                    maximized,
                } => match result {
                    Ok(()) => layers.apply_toggle(bounds, maximized),
                    Err(error) => eprintln!("git-workspace: {error}"),
                },
                layer::LayerJobResult::Close(result) => {
                    if let Err(error) = result {
                        eprintln!("git-workspace: {error}");
                    }
                }
            }
        }
        while let Ok(outcome) = dialog_rx.try_recv() {
            let now = Instant::now();
            match outcome {
                ops::DialogOutcome::ReflogMenu { entry, action } => {
                    state.op.dialog_open = false;
                    state.op.last_result = None;
                    state.op.result_at = None;
                    if let Some(action) = action {
                        let _ = perform_reflog_entry_action(
                            &mut state, &dialog_tx, &session, &clipboard, &entry, action, now,
                        );
                    }
                }
                ops::DialogOutcome::CopyTagName { name } => {
                    state.op.dialog_open = false;
                    state.op.last_result = None;
                    state.op.result_at = None;
                    clipboard.submit_named(name.clone(), name);
                }
                other => {
                    ops::finish_dialog_with_session(&mut state, other, &writer, &session, now);
                }
            }
            if state
                .graph_search
                .as_ref()
                .is_some_and(|search| search.needs_resolve)
                && matches!(state.view, ViewState::Graph { .. })
            {
                let initial = state
                    .graph_search
                    .as_ref()
                    .is_some_and(|search| search.cursor.is_none());
                if advance_graph_search(&mut state, initial, now) {
                    let (rows, _) = crate::viewer::terminal_size().unwrap_or((24, 80));
                    state.reveal_selected_graph(render::graph_list_height(rows));
                }
            }
            sync_state(own_block.as_deref(), &state);
            paint(&mut out, &state, sync, theme)?;
        }
        while let Some(completion) = writer.try_recv() {
            let now = Instant::now();
            ops::finish_write(&mut state, completion, now);
            ops::start_pending_dialog(&mut state, &dialog_tx, &session, now);
            sync_state(own_block.as_deref(), &state);
            paint(&mut out, &state, sync, theme)?;
        }
        while let Some(notice) = clipboard.try_recv() {
            ops::show_notice(&mut state, true, notice.message, Instant::now());
            sync_state(own_block.as_deref(), &state);
            paint(&mut out, &state, sync, theme)?;
        }
        while let Some(result) = tab_worker.try_recv() {
            match result {
                Ok(()) => ops::show_notice(
                    &mut state,
                    true,
                    "opened worktree in new tab",
                    Instant::now(),
                ),
                Err(error) => ops::show_notice(&mut state, false, error, Instant::now()),
            }
            sync_state(own_block.as_deref(), &state);
            paint(&mut out, &state, sync, theme)?;
        }
        state.op.expire_notice(Instant::now());
        let mut control_messages: Vec<socket::ControlMessage> = Vec::new();
        if !state.op.dialog_open {
            control_messages.append(&mut queued_navigates);
        }
        while let Ok(message) = control_rx.try_recv() {
            if let socket::ControlRequest::Navigate(nav) = &message.request
                && should_queue_navigate(state.op.dialog_open, &state.repo.root, nav)
            {
                queued_navigates.push(message);
                continue;
            }
            control_messages.push(message);
        }
        for message in control_messages {
            let result: std::result::Result<(), String> = match message.request {
                socket::ControlRequest::Refresh => {
                    state.bump_generation();
                    sync_state(own_block.as_deref(), &state);
                    paint(&mut out, &state, sync, theme).map_err(|error| error.to_string())
                }
                socket::ControlRequest::Navigate(nav) => {
                    let sync_action = match &nav.target {
                        socket::NavigateTarget::Sync { action } => Some(*action),
                        _ => None,
                    };
                    let add_ignore = match &nav.target {
                        socket::NavigateTarget::AddIgnore { path, kind, target } => {
                            Some((path.clone(), *kind, *target))
                        }
                        _ => None,
                    };
                    apply_navigate_with_pending_worktree(
                        &mut state,
                        nav,
                        &mut last_stamp,
                        &mut pending_worktree,
                    );
                    if let Some(action) = sync_action {
                        perform_sync_action(
                            &mut state,
                            &writer,
                            &dialog_tx,
                            &session,
                            action,
                            Instant::now(),
                        );
                    }
                    if let Some((path, kind, target)) = add_ignore {
                        let repo = state.repo.clone();
                        let _ = ops::submit_write(
                            &mut state,
                            &writer,
                            ops::WriteJob::AddIgnore {
                                repo,
                                path,
                                kind,
                                target,
                            },
                            Instant::now(),
                        );
                    }
                    sync_state(own_block.as_deref(), &state);
                    paint(&mut out, &state, sync, theme).map_err(|error| error.to_string())
                }
            };
            let _ = message.reply.send(result);
        }
        if let Some(bounds) = layers.poll_save(Instant::now()) {
            let _ = layer::save_bounds(&bounds_file, bounds);
        }
        if RESIZED.swap(false, Ordering::Relaxed) {
            if let Some(block) = own_block.as_deref() {
                worker.submit(layer::LayerJob::ReadPaneSize {
                    block_id: block.to_string(),
                });
            }
            paint(&mut out, &state, sync, theme)?;
        }
        match next_input(&mut queued_inputs, &input_rx, Duration::from_millis(20)) {
            Ok(input) => {
                let intent = input::map_input(input);
                let shift_click = matches!(intent, input::Intent::ShiftClick(_));
                let escape_key = matches!(intent, input::Intent::Escape);
                let redraw = match intent {
                    input::Intent::Quit | input::Intent::Escape => {
                        if escape_key
                            && matches!(state.view, ViewState::FileDiff { .. })
                            && state
                                .file_diff
                                .patch
                                .as_mut()
                                .is_some_and(|patch| patch.clear_selection())
                        {
                            true
                        } else {
                            layers.drag_end("cancel");
                            if let Some(layer_id) = layers.layer_id().map(str::to_string) {
                                worker.submit(layer::LayerJob::Close { layer_id });
                                let deadline = Instant::now() + Duration::from_secs(3);
                                while Instant::now() < deadline {
                                    match worker.recv_timeout(
                                        deadline.saturating_duration_since(Instant::now()),
                                    ) {
                                        Ok(layer::LayerJobResult::Close(Err(error))) => {
                                            eprintln!("git-workspace: {error}");
                                            break;
                                        }
                                        Ok(layer::LayerJobResult::Close(Ok(()))) | Err(_) => break,
                                        Ok(_) => {}
                                    }
                                }
                            }
                            break 'serve;
                        }
                    }
                    input::Intent::Click(click) | input::Intent::ShiftClick(click) => {
                        let (rows, cols) = crate::viewer::terminal_size().unwrap_or((24, 80));
                        let mut redraw = false;
                        let was_dragging = layers.is_dragging();
                        if was_dragging && click.row != 1 {
                            layers.trace_mouse_event("press", Some((click.col, click.row)));
                        }
                        if click.row == 1 {
                            let control = render::title_control_at(cols, click.col);
                            if was_dragging && control.is_some() {
                                layers.trace_mouse_event("press", Some((click.col, click.row)));
                            }
                            match control {
                                Some(render::TitleControl::Minimize) => {
                                    if let Some(layer_id) = layers.layer_id().map(str::to_string) {
                                        layers.note_minimized();
                                        worker.submit(layer::LayerJob::Minimize { layer_id });
                                    }
                                }
                                Some(render::TitleControl::Maximize) => {
                                    if let Some((layer_id, bounds, maximized)) =
                                        layers.toggle_target()
                                    {
                                        worker.submit(layer::LayerJob::ToggleMaximize {
                                            layer_id,
                                            bounds,
                                            maximized,
                                        });
                                    }
                                }
                                Some(render::TitleControl::Close) => {
                                    if let Some(layer_id) = layers.layer_id().map(str::to_string) {
                                        worker.submit(layer::LayerJob::Close { layer_id });
                                        let deadline = Instant::now() + Duration::from_secs(3);
                                        while Instant::now() < deadline {
                                            match worker.recv_timeout(
                                                deadline.saturating_duration_since(Instant::now()),
                                            ) {
                                                Ok(layer::LayerJobResult::Close(Err(error))) => {
                                                    eprintln!("git-workspace: {error}");
                                                    break;
                                                }
                                                Ok(layer::LayerJobResult::Close(Ok(())))
                                                | Err(_) => break,
                                                Ok(_) => {}
                                            }
                                        }
                                    }
                                    break 'serve;
                                }
                                None => {
                                    let started =
                                        layers.drag_start(click.col, click.row, cols, rows);
                                    if was_dragging && !started {
                                        layers.trace_mouse_event(
                                            "press",
                                            Some((click.col, click.row)),
                                        );
                                    }
                                }
                            }
                        } else if render::footer_cancel_at(&state, cols, rows, click.row, click.col)
                        {
                            redraw = if ops::cancel_running(&mut state) {
                                true
                            } else {
                                cancel_graph_search(&mut state)
                            };
                        } else if let Some(action) =
                            render::banner_action_at(&state, cols, click.row, click.col)
                        {
                            redraw = perform_banner_action(
                                &mut state,
                                &writer,
                                &dialog_tx,
                                &session,
                                action,
                                Instant::now(),
                            );
                        } else if matches!(state.view, ViewState::Changes { .. }) {
                            if render::changes_worktrees_link_at(&state, cols, click.row, click.col)
                            {
                                state.push_view(ViewState::Worktrees {
                                    selected: None,
                                    scroll: 0,
                                });
                                redraw = true;
                            } else if render::changes_stash_link_at(
                                &state, cols, click.row, click.col,
                            ) {
                                let job = ops::DialogJob::StashCreate {
                                    repo: state.repo.clone(),
                                };
                                let _ = ops::start_dialog(
                                    &mut state,
                                    &dialog_tx,
                                    &session,
                                    job,
                                    Instant::now(),
                                );
                                redraw = true;
                            } else if render::changes_set_upstream_link_at(
                                &state, cols, click.row, click.col,
                            ) {
                                if let Head::Branch(branch) = state.repo.head.clone() {
                                    let job = ops::DialogJob::SetUpstream {
                                        repo: state.repo.clone(),
                                        branch,
                                    };
                                    let _ = ops::start_dialog(
                                        &mut state,
                                        &dialog_tx,
                                        &session,
                                        job,
                                        Instant::now(),
                                    );
                                }
                                redraw = true;
                            } else if let Some(action) =
                                render::changes_sync_action_at(&state, cols, click.row, click.col)
                            {
                                redraw = perform_sync_action(
                                    &mut state,
                                    &writer,
                                    &dialog_tx,
                                    &session,
                                    action,
                                    Instant::now(),
                                );
                            } else if let Some(action) =
                                render::changes_action_at(&state, cols, click.row, click.col)
                            {
                                redraw = perform_action(
                                    &mut state,
                                    &writer,
                                    &dialog_tx,
                                    &session,
                                    action,
                                    Instant::now(),
                                );
                            } else if let Some(hunk) = render::changes_preview_hunk_link_at(
                                &state, cols, rows, click.row, click.col,
                            ) {
                                redraw = perform_hunk_click(
                                    &mut state,
                                    &writer,
                                    &dialog_tx,
                                    &session,
                                    PatchOwner::ChangesPreview,
                                    hunk,
                                    Instant::now(),
                                );
                            } else if let Some(selection) =
                                render::changes_row_at(&state, rows, click.row)
                            {
                                if let ViewState::Changes { selected, .. } = &mut state.view {
                                    *selected = Some(selection);
                                }
                                redraw = true;
                            }
                        } else if matches!(state.view, ViewState::FileDiff { .. }) {
                            if let Some(action) =
                                render::file_diff_action_at(&state, cols, click.row, click.col)
                            {
                                redraw = perform_action(
                                    &mut state,
                                    &writer,
                                    &dialog_tx,
                                    &session,
                                    action,
                                    Instant::now(),
                                );
                            } else if let Some(hunk) = render::file_diff_hunk_link_at(
                                &state, cols, rows, click.row, click.col,
                            ) {
                                redraw = perform_hunk_click(
                                    &mut state,
                                    &writer,
                                    &dialog_tx,
                                    &session,
                                    PatchOwner::FileDiff,
                                    hunk,
                                    Instant::now(),
                                );
                            } else if let Some(line) =
                                render::file_diff_line_at(&state, cols, rows, click.row, click.col)
                                && let Some(patch) = state.file_diff.patch.as_mut()
                            {
                                redraw = if shift_click {
                                    patch.extend_to(line)
                                } else {
                                    patch.toggle_line(line)
                                };
                            }
                        } else if matches!(state.view, ViewState::Compare { .. }) {
                            if let Some(action) =
                                render::compare_action_at(&state, cols, click.row, click.col)
                            {
                                redraw = perform_compare_action(&mut state, action);
                            } else if let Some(path) =
                                render::compare_row_at(&state, rows, click.row)
                                && let ViewState::Compare { selected, .. } = &mut state.view
                                && selected.as_ref() != Some(&path)
                            {
                                *selected = Some(path);
                                redraw = true;
                            }
                        } else if matches!(state.view, ViewState::SessionChanges { .. }) {
                            if let Some(action) =
                                render::session_action_at(&state, cols, click.row, click.col)
                            {
                                redraw = perform_session_action(&mut state, action);
                            } else if let Some(path) =
                                render::session_row_at(&state, rows, click.row)
                                && let ViewState::SessionChanges { selected, .. } = &mut state.view
                                && selected.as_ref() != Some(&path)
                            {
                                *selected = Some(path);
                                state.session.preview = state::DiffPreview::default();
                                redraw = true;
                            }
                        } else if matches!(state.view, ViewState::Graph { .. }) {
                            if render::graph_load_more_at(&state, cols, rows, click.row, click.col)
                            {
                                redraw = resume_graph_load_more(&mut state);
                            } else if let Some(action) =
                                render::graph_filter_action_at(&state, cols, click.row, click.col)
                            {
                                redraw = perform_graph_filter_action(&mut state, action);
                            } else if let Some(action) =
                                render::graph_sync_action_at(&state, cols, click.row, click.col)
                            {
                                redraw = perform_sync_action(
                                    &mut state,
                                    &writer,
                                    &dialog_tx,
                                    &session,
                                    action,
                                    Instant::now(),
                                );
                            } else if let Some(action) =
                                render::graph_action_at(&state, cols, click.row, click.col)
                            {
                                redraw = match action {
                                    render::GraphAction::Compare => {
                                        let repo = state.repo.clone();
                                        let _ = ops::start_dialog(
                                            &mut state,
                                            &dialog_tx,
                                            &session,
                                            ops::DialogJob::CompareBranches { repo },
                                            Instant::now(),
                                        );
                                        true
                                    }
                                    render::GraphAction::NewBranch => {
                                        match state
                                            .selected_graph_commit()
                                            .map(|commit| commit.id.clone())
                                        {
                                            Some(oid) => {
                                                let job = ops::DialogJob::CreateBranch {
                                                    repo: state.repo.clone(),
                                                    source: BranchSource::Commit(oid),
                                                };
                                                let _ = ops::start_dialog(
                                                    &mut state,
                                                    &dialog_tx,
                                                    &session,
                                                    job,
                                                    Instant::now(),
                                                );
                                                true
                                            }
                                            None => false,
                                        }
                                    }
                                    other => perform_graph_action(&mut state, other, &clipboard),
                                };
                            } else if let Some(link) =
                                render::graph_agent_at(&state, cols, rows, click.row, click.col)
                            {
                                redraw = open_session_changes_from_link(&mut state, &link);
                            } else if let Some(tag) =
                                render::graph_tag_at(&state, cols, rows, click.row, click.col)
                            {
                                redraw = open_tag_menu(
                                    &mut state,
                                    &dialog_tx,
                                    &session,
                                    &tag.name,
                                    Instant::now(),
                                );
                            } else if let Some(git_ref) =
                                render::graph_ref_at(&state, cols, rows, click.row, click.col)
                            {
                                redraw = perform_checkout_branch(
                                    &mut state,
                                    &dialog_tx,
                                    &session,
                                    &git_ref.name,
                                    Instant::now(),
                                );
                            } else if let Some(oid) = render::graph_row_at(&state, rows, click.row)
                            {
                                if let ViewState::Graph { selected, .. } = &mut state.view {
                                    *selected = Some(oid);
                                }
                                redraw = true;
                            }
                        } else if matches!(state.view, ViewState::Commit { .. }) {
                            if let Some(action) =
                                render::commit_action_at(&state, cols, click.row, click.col)
                            {
                                redraw = match action {
                                    render::CommitAction::CompareHead
                                    | render::CommitAction::CompareTree
                                    | render::CommitAction::Revert
                                    | render::CommitAction::CherryPick
                                    | render::CommitAction::Checkout
                                    | render::CommitAction::Amend
                                    | render::CommitAction::Reset
                                    | render::CommitAction::NewBranch => perform_commit_git_action(
                                        &mut state,
                                        &dialog_tx,
                                        &session,
                                        action,
                                        Instant::now(),
                                    ),
                                    other => perform_commit_action(&mut state, other, &clipboard),
                                };
                            } else if let Some(link) = render::commit_agent_at(&state, click.row) {
                                redraw = open_session_changes_from_link(&mut state, &link);
                            } else if let Some(tag) =
                                render::commit_tag_at(&state, cols, click.row, click.col)
                            {
                                redraw = open_tag_menu(
                                    &mut state,
                                    &dialog_tx,
                                    &session,
                                    &tag.name,
                                    Instant::now(),
                                );
                            } else if let Some(path) =
                                render::commit_file_at(&state, cols, rows, click.row)
                                && let ViewState::Commit { selected_file, .. } = &mut state.view
                                && selected_file.as_ref() != Some(&path)
                            {
                                *selected_file = Some(path);
                                state.commit.preview = state::DiffPreview::default();
                                redraw = true;
                            }
                        } else if matches!(state.view, ViewState::Worktrees { .. }) {
                            if let Some(action) =
                                render::worktrees_action_at(&state, cols, click.row, click.col)
                            {
                                redraw = perform_worktrees_action(
                                    &mut state,
                                    &writer,
                                    &dialog_tx,
                                    &session,
                                    &tab_worker,
                                    action,
                                    Instant::now(),
                                );
                            } else if let Some(path) =
                                render::worktree_row_at(&state, rows, click.row)
                                && let ViewState::Worktrees { selected, .. } = &mut state.view
                            {
                                *selected = Some(path);
                                redraw = true;
                            }
                        } else if matches!(state.view, ViewState::BranchCompare { .. }) {
                            let tab = match &state.view {
                                ViewState::BranchCompare { tab, .. } => *tab,
                                _ => state::CompareTab::MergeBase,
                            };
                            if render::branch_compare_swap_at(&state, cols, click.row, click.col) {
                                redraw = swap_branch_compare(&mut state);
                            } else if let Some(next_tab) =
                                render::branch_compare_tab_at(&state, cols, click.row, click.col)
                            {
                                redraw = set_branch_compare_tab(&mut state, next_tab);
                            } else if let Some(action) =
                                render::branch_compare_action_at(&state, cols, click.row, click.col)
                            {
                                redraw = perform_branch_compare_action(&mut state, action);
                            } else if tab == state::CompareTab::Commits {
                                if let Some(oid) =
                                    render::branch_compare_commit_row_at(&state, rows, click.row)
                                    && let ViewState::BranchCompare {
                                        selected_commit, ..
                                    } = &mut state.view
                                    && selected_commit.as_ref() != Some(&oid)
                                {
                                    *selected_commit = Some(oid);
                                    redraw = true;
                                }
                            } else if let Some(path) =
                                render::branch_compare_file_row_at(&state, rows, click.row)
                            {
                                let changed =
                                    if let ViewState::BranchCompare { selected_file, .. } =
                                        &mut state.view
                                    {
                                        if selected_file.as_ref() != Some(&path) {
                                            *selected_file = Some(path);
                                            true
                                        } else {
                                            false
                                        }
                                    } else {
                                        false
                                    };
                                if changed {
                                    state.branch_compare.preview = state::DiffPreview::default();
                                    redraw = true;
                                }
                            }
                        } else if matches!(state.view, ViewState::History { .. }) {
                            if let Some(action) =
                                render::history_action_at(&state, cols, click.row, click.col)
                            {
                                redraw = perform_history_action(&mut state, action);
                            } else if let Some(oid) =
                                render::history_row_at(&state, rows, click.row)
                            {
                                let changed =
                                    if let ViewState::History { selected, .. } = &mut state.view {
                                        if selected.as_ref() != Some(&oid) {
                                            *selected = Some(oid);
                                            true
                                        } else {
                                            false
                                        }
                                    } else {
                                        false
                                    };
                                if changed {
                                    state.history.preview = state::DiffPreview::default();
                                    redraw = true;
                                }
                            }
                        } else if matches!(state.view, ViewState::Stash { .. }) {
                            if let Some(action) =
                                render::stash_action_at(&state, cols, click.row, click.col)
                            {
                                redraw = perform_stash_action(
                                    &mut state,
                                    &dialog_tx,
                                    &session,
                                    action,
                                    Instant::now(),
                                );
                            } else if let Some((part, path)) =
                                render::stash_file_at(&state, cols, rows, click.row)
                                && let ViewState::Stash { selected, .. } = &mut state.view
                                && selected.as_ref() != Some(&(part, path.clone()))
                            {
                                *selected = Some((part, path));
                                state.stash.preview = state::DiffPreview::default();
                                redraw = true;
                            }
                        } else if matches!(state.view, ViewState::Reflog { .. }) {
                            if render::reflog_ref_link_at(&state, cols, click.row, click.col) {
                                redraw = open_reflog_ref_picker(
                                    &mut state,
                                    &dialog_tx,
                                    &session,
                                    Instant::now(),
                                );
                            } else if let Some(action) =
                                render::reflog_action_at(&state, cols, click.row, click.col)
                            {
                                redraw = perform_reflog_action(
                                    &mut state,
                                    &dialog_tx,
                                    &session,
                                    &clipboard,
                                    action,
                                    Instant::now(),
                                );
                            } else if render::reflog_retry_at(
                                &state, cols, rows, click.row, click.col,
                            ) {
                                state.retry_reflog_load_more();
                                redraw = true;
                            } else if let Some(index) =
                                render::reflog_row_at(&state, rows, click.row)
                                && let ViewState::Reflog { selected, .. } = &mut state.view
                                && *selected != Some(index)
                            {
                                *selected = Some(index);
                                redraw = true;
                            }
                        } else if matches!(state.view, ViewState::Blame { .. }) {
                            if let Some(action) =
                                render::blame_action_at(&state, cols, click.row, click.col)
                            {
                                redraw = perform_blame_action(&mut state, action);
                            } else if let Some(oid) =
                                render::blame_gutter_at(&state, cols, rows, click.row, click.col)
                            {
                                if state
                                    .commit
                                    .detail
                                    .as_ref()
                                    .is_none_or(|detail| detail.commit.id != oid)
                                {
                                    state.commit = state::CommitViewState::default();
                                    state.commit.loading = true;
                                }
                                state.push_view(ViewState::Commit {
                                    id: oid,
                                    selected_file: None,
                                    scroll: 0,
                                });
                                redraw = true;
                            } else if let Some(line) =
                                render::blame_row_line(&state, rows, click.row)
                                && let ViewState::Blame { selected_line, .. } = &mut state.view
                                && *selected_line != Some(line)
                            {
                                *selected_line = Some(line);
                                redraw = true;
                            }
                        } else if matches!(state.view, ViewState::Blob { .. })
                            && render::blob_back_at(cols, click.row, click.col)
                        {
                            redraw = state.back();
                        }
                        redraw
                    }
                    input::Intent::Drag(click) => {
                        if layers.is_dragging() {
                            layers.trace_mouse_event("drag", Some((click.col, click.row)));
                        }
                        if let Some(bounds) = layers.drag_move(click.col, click.row, Instant::now())
                            && let Some(layer_id) = layers.layer_id().map(str::to_string)
                        {
                            submit_resize(
                                Arc::clone(&rex),
                                session.clone(),
                                layer_id,
                                bounds,
                                layer_tx.clone(),
                            );
                        }
                        false
                    }
                    input::Intent::Release => {
                        if layers.is_dragging() {
                            layers.trace_mouse_event("release", None);
                        }
                        layers.drag_end("release");
                        false
                    }
                    input::Intent::Focus(false) => {
                        layers.drag_end("focus-out");
                        false
                    }
                    input::Intent::Hover(click) => {
                        if layers.is_dragging() {
                            layers.trace_mouse_event("hover", Some((click.col, click.row)));
                        }
                        false
                    }
                    input::Intent::Focus(true) => {
                        let mut redraw = false;
                        if appearance_probe.begin_query(Instant::now()) {
                            let _ = out.write_all(crate::appearance::QUERY_BACKGROUND);
                            let _ = out.flush();
                        }
                        if layers.is_visible() && view_needs_status(&state) {
                            last_status_refresh = Instant::now();
                            state.bump_generation();
                            redraw = true;
                        }
                        redraw
                    }
                    input::Intent::Background(rgb) => {
                        let changed = appearance_probe.on_background(rgb, Instant::now());
                        theme = appearance_probe.theme();
                        changed
                    }
                    input::Intent::Back => state.back(),
                    input::Intent::RightClick(click) => {
                        let (rows, cols) = crate::viewer::terminal_size().unwrap_or((24, 80));
                        if matches!(state.view, ViewState::Reflog { .. }) {
                            if let Some(index) = render::reflog_row_at(&state, rows, click.row) {
                                if let ViewState::Reflog { selected, .. } = &mut state.view {
                                    *selected = Some(index);
                                }
                                open_reflog_menu(&mut state, &dialog_tx, &session, Instant::now())
                            } else {
                                false
                            }
                        } else if matches!(state.view, ViewState::Graph { .. }) {
                            if let Some(git_ref) =
                                render::graph_any_ref_at(&state, cols, rows, click.row, click.col)
                            {
                                if git_ref.kind == RefKind::Tag {
                                    open_tag_menu(
                                        &mut state,
                                        &dialog_tx,
                                        &session,
                                        &git_ref.name,
                                        Instant::now(),
                                    )
                                } else {
                                    open_branch_compare(
                                        &mut state,
                                        git_ref.name,
                                        "HEAD".to_string(),
                                    )
                                }
                            } else if let Some(oid) = render::graph_row_at(&state, rows, click.row)
                            {
                                if let ViewState::Graph { selected, .. } = &mut state.view {
                                    *selected = Some(oid);
                                }
                                open_commit_menu(&mut state, &dialog_tx, &session, Instant::now())
                            } else {
                                false
                            }
                        } else if matches!(state.view, ViewState::Commit { .. }) {
                            if let Some(tag) =
                                render::commit_tag_at(&state, cols, click.row, click.col)
                            {
                                open_tag_menu(
                                    &mut state,
                                    &dialog_tx,
                                    &session,
                                    &tag.name,
                                    Instant::now(),
                                )
                            } else {
                                open_commit_menu(&mut state, &dialog_tx, &session, Instant::now())
                            }
                        } else {
                            let clicked = match &state.view {
                                ViewState::Changes { .. } => {
                                    render::changes_row_at(&state, rows, click.row)
                                }
                                _ => None,
                            };
                            let clicked_conflict = clicked.clone().filter(|(_, path)| {
                                state
                                    .changes
                                    .status
                                    .as_ref()
                                    .is_some_and(|status| status.conflicted.contains(path))
                            });
                            let clicked_untracked = clicked.filter(|(_, path)| {
                                state
                                    .changes
                                    .status
                                    .as_ref()
                                    .is_some_and(|status| status.untracked.contains(path))
                            });
                            let file_diff_conflict =
                                matches!(state.view, ViewState::FileDiff { .. })
                                    && state.selected_conflict_entry().is_some();
                            if let Some((side, path)) =
                                clicked_conflict.as_ref().or(clicked_untracked.as_ref())
                                && let ViewState::Changes { selected, .. } = &mut state.view
                            {
                                *selected = Some((*side, path.clone()));
                            }
                            if clicked_conflict.is_some() || file_diff_conflict {
                                open_conflict_menu(&mut state, &dialog_tx, &session, Instant::now())
                            } else if clicked_untracked.is_some() {
                                open_ignore_menu(&mut state, &dialog_tx, &session, Instant::now())
                            } else {
                                false
                            }
                        }
                    }
                    input::Intent::SelectUp | input::Intent::SelectDown => {
                        let delta = if matches!(intent, input::Intent::SelectUp) {
                            -1
                        } else {
                            1
                        };
                        let (rows, cols) = crate::viewer::terminal_size().unwrap_or((24, 80));
                        if matches!(state.view, ViewState::Graph { .. }) {
                            let changed = state.move_graph_selection(delta);
                            state.reveal_selected_graph(render::graph_list_height(rows));
                            changed
                        } else if matches!(state.view, ViewState::Commit { .. }) {
                            let changed = state.move_commit_file_selection(delta);
                            if changed {
                                state.commit.preview = state::DiffPreview::default();
                            }
                            changed
                        } else if matches!(state.view, ViewState::Compare { .. }) {
                            let changed = state.move_compare_selection(delta);
                            state.reveal_selected_compare(render::compare_list_height(rows));
                            changed
                        } else if matches!(state.view, ViewState::SessionChanges { .. }) {
                            let changed = state.move_session_selection(delta);
                            if changed {
                                state.session.preview = state::DiffPreview::default();
                            }
                            state.reveal_selected_session(render::session_list_height(rows));
                            changed
                        } else if matches!(state.view, ViewState::Worktrees { .. }) {
                            let changed = state.move_worktree_selection(delta);
                            state.reveal_selected_worktree(render::worktrees_list_height(rows));
                            changed
                        } else if matches!(state.view, ViewState::Blame { .. }) {
                            let changed = state.move_blame_selection(delta);
                            state.reveal_selected_blame(render::blame_list_height(rows));
                            changed
                        } else if matches!(state.view, ViewState::BranchCompare { .. }) {
                            let tab = match &state.view {
                                ViewState::BranchCompare { tab, .. } => *tab,
                                _ => state::CompareTab::MergeBase,
                            };
                            if tab == state::CompareTab::Commits {
                                let changed = state.move_branch_compare_commit_selection(delta);
                                state.reveal_selected_branch_compare_commit(
                                    render::branch_compare_list_height(rows),
                                );
                                changed
                            } else {
                                let changed = state.move_branch_compare_file_selection(delta);
                                state.reveal_selected_branch_compare_file(
                                    render::branch_compare_list_height(rows),
                                );
                                changed
                            }
                        } else if matches!(state.view, ViewState::History { .. }) {
                            let changed = state.move_history_selection(delta);
                            state.reveal_selected_history(render::history_list_height(rows));
                            changed
                        } else if matches!(state.view, ViewState::Stash { .. }) {
                            let changed = state.move_stash_file_selection(delta);
                            if changed
                                && let Some(scroll) =
                                    render::stash_selection_scroll(&state, cols, rows)
                                && let ViewState::Stash {
                                    scroll: current, ..
                                } = &mut state.view
                            {
                                *current = scroll;
                            }
                            changed
                        } else if matches!(state.view, ViewState::Reflog { .. }) {
                            let changed = state.move_reflog_selection(delta);
                            state.reveal_selected_reflog(render::reflog_list_height(rows));
                            changed
                        } else if matches!(state.view, ViewState::Blob { .. }) {
                            state.scroll_by(delta);
                            true
                        } else if matches!(state.view, ViewState::FileDiff { .. }) {
                            let changed = state
                                .file_diff
                                .patch
                                .as_mut()
                                .is_some_and(|patch| patch.move_cursor(delta));
                            if changed {
                                reveal_file_diff_cursor(
                                    &mut state,
                                    render::file_diff_line_height(rows),
                                );
                            }
                            changed
                        } else {
                            let changed = state.move_selection(delta);
                            state.reveal_selected_change(render::changes_list_height(rows));
                            changed
                        }
                    }
                    input::Intent::Open => {
                        if matches!(state.view, ViewState::Graph { .. }) {
                            perform_graph_action(
                                &mut state,
                                render::GraphAction::OpenDetails,
                                &clipboard,
                            )
                        } else if matches!(state.view, ViewState::Commit { .. }) {
                            perform_commit_action(
                                &mut state,
                                render::CommitAction::OpenDiff,
                                &clipboard,
                            )
                        } else if matches!(state.view, ViewState::Compare { .. }) {
                            perform_compare_action(&mut state, render::CompareAction::OpenDiff)
                        } else if matches!(state.view, ViewState::SessionChanges { .. }) {
                            perform_session_action(&mut state, render::SessionAction::OpenDiff)
                        } else if matches!(state.view, ViewState::Worktrees { .. }) {
                            perform_worktrees_action(
                                &mut state,
                                &writer,
                                &dialog_tx,
                                &session,
                                &tab_worker,
                                render::WorktreesAction::Switch,
                                Instant::now(),
                            )
                        } else if matches!(state.view, ViewState::BranchCompare { .. }) {
                            let action = match &state.view {
                                ViewState::BranchCompare {
                                    tab: state::CompareTab::Commits,
                                    ..
                                } => render::BranchCompareAction::OpenCommit,
                                _ => render::BranchCompareAction::OpenDiff,
                            };
                            perform_branch_compare_action(&mut state, action)
                        } else if matches!(state.view, ViewState::History { .. }) {
                            perform_history_action(&mut state, render::HistoryAction::OpenCommit)
                        } else if matches!(state.view, ViewState::Blame { .. }) {
                            perform_blame_action(&mut state, render::BlameAction::OpenDiff)
                        } else if matches!(state.view, ViewState::Reflog { .. }) {
                            perform_reflog_action(
                                &mut state,
                                &dialog_tx,
                                &session,
                                &clipboard,
                                render::ReflogAction::OpenCommit,
                                Instant::now(),
                            )
                        } else if matches!(state.view, ViewState::Stash { .. }) {
                            perform_stash_action(
                                &mut state,
                                &dialog_tx,
                                &session,
                                render::StashDetailAction::OpenDiff,
                                Instant::now(),
                            )
                        } else if matches!(state.view, ViewState::Blob { .. }) {
                            false
                        } else {
                            perform_action(
                                &mut state,
                                &writer,
                                &dialog_tx,
                                &session,
                                render::ChangesAction::OpenDiff,
                                Instant::now(),
                            )
                        }
                    }
                    input::Intent::CopySha => {
                        if matches!(state.view, ViewState::Graph { .. }) {
                            perform_graph_action(
                                &mut state,
                                render::GraphAction::CopySha,
                                &clipboard,
                            )
                        } else if matches!(state.view, ViewState::Reflog { .. }) {
                            perform_reflog_action(
                                &mut state,
                                &dialog_tx,
                                &session,
                                &clipboard,
                                render::ReflogAction::CopySha,
                                Instant::now(),
                            )
                        } else if matches!(state.view, ViewState::Commit { .. }) {
                            perform_commit_action(
                                &mut state,
                                render::CommitAction::CopySha,
                                &clipboard,
                            )
                        } else {
                            false
                        }
                    }
                    input::Intent::Reflog => {
                        if matches!(state.view, ViewState::Graph { .. }) {
                            open_reflog_view(&mut state)
                        } else {
                            false
                        }
                    }
                    input::Intent::Filter => {
                        if matches!(state.view, ViewState::Graph { .. }) {
                            let current = state.graph.filter.clone();
                            let suggested_path = previous_view_file(&state);
                            let _ = ops::start_dialog(
                                &mut state,
                                &dialog_tx,
                                &session,
                                ops::DialogJob::GraphFilterPicker {
                                    current,
                                    suggested_path,
                                },
                                Instant::now(),
                            );
                            true
                        } else {
                            false
                        }
                    }
                    input::Intent::Search => {
                        if matches!(state.view, ViewState::Graph { .. }) {
                            let _ = ops::start_dialog(
                                &mut state,
                                &dialog_tx,
                                &session,
                                ops::DialogJob::FindCommit,
                                Instant::now(),
                            );
                            true
                        } else {
                            false
                        }
                    }
                    input::Intent::NextMatch => {
                        if matches!(state.view, ViewState::Graph { .. })
                            && state.graph_search.is_some()
                        {
                            let initial = state
                                .graph_search
                                .as_ref()
                                .is_some_and(|search| search.cursor.is_none());
                            let now = Instant::now();
                            let changed = advance_graph_search(&mut state, initial, now);
                            if changed {
                                let (rows, _) = crate::viewer::terminal_size().unwrap_or((24, 80));
                                state.reveal_selected_graph(render::graph_list_height(rows));
                            }
                            true
                        } else if matches!(state.view, ViewState::Worktrees { .. }) {
                            perform_worktrees_action(
                                &mut state,
                                &writer,
                                &dialog_tx,
                                &session,
                                &tab_worker,
                                render::WorktreesAction::NewWorktree,
                                Instant::now(),
                            )
                        } else {
                            false
                        }
                    }
                    input::Intent::NewTab => {
                        if matches!(state.view, ViewState::Worktrees { .. }) {
                            perform_worktrees_action(
                                &mut state,
                                &writer,
                                &dialog_tx,
                                &session,
                                &tab_worker,
                                render::WorktreesAction::OpenInNewTab,
                                Instant::now(),
                            )
                        } else {
                            false
                        }
                    }
                    input::Intent::History => {
                        if matches!(state.view, ViewState::Changes { .. }) {
                            match state.selected_change() {
                                Some(row) => open_file_history(&mut state, row.path),
                                None => false,
                            }
                        } else if let ViewState::FileDiff { path, .. } = &state.view {
                            let path = path.clone();
                            open_file_history(&mut state, path)
                        } else {
                            false
                        }
                    }
                    input::Intent::ViewFile => {
                        if matches!(state.view, ViewState::History { .. }) {
                            perform_history_action(&mut state, render::HistoryAction::ViewFile)
                        } else {
                            false
                        }
                    }
                    input::Intent::Prune => {
                        if matches!(state.view, ViewState::Blame { .. }) {
                            perform_blame_action(&mut state, render::BlameAction::BlameParent)
                        } else if matches!(state.view, ViewState::Worktrees { .. }) {
                            perform_worktrees_action(
                                &mut state,
                                &writer,
                                &dialog_tx,
                                &session,
                                &tab_worker,
                                render::WorktreesAction::Prune,
                                Instant::now(),
                            )
                        } else {
                            false
                        }
                    }
                    input::Intent::KeepOurs => perform_conflict_side(
                        &mut state,
                        &writer,
                        &dialog_tx,
                        &session,
                        conflict::Side::Ours,
                        Instant::now(),
                    ),
                    input::Intent::KeepTheirs => perform_conflict_side(
                        &mut state,
                        &writer,
                        &dialog_tx,
                        &session,
                        conflict::Side::Theirs,
                        Instant::now(),
                    ),
                    input::Intent::OpenEditor => {
                        perform_conflict_editor(&mut state, &session, Instant::now())
                    }
                    input::Intent::ConflictMenu => {
                        if matches!(state.view, ViewState::Reflog { .. }) {
                            open_reflog_menu(&mut state, &dialog_tx, &session, Instant::now())
                        } else if matches!(state.view, ViewState::Graph { .. })
                            || matches!(state.view, ViewState::Commit { .. })
                        {
                            open_commit_menu(&mut state, &dialog_tx, &session, Instant::now())
                        } else if matches!(state.view, ViewState::Changes { .. })
                            && state
                                .selected_change()
                                .is_some_and(|row| row.side == state::ChangesSide::Untracked)
                        {
                            open_ignore_menu(&mut state, &dialog_tx, &session, Instant::now())
                        } else {
                            open_conflict_menu(&mut state, &dialog_tx, &session, Instant::now())
                        }
                    }
                    input::Intent::Stage => perform_diff_or_whole_file_action(
                        &mut state,
                        &writer,
                        &dialog_tx,
                        &session,
                        render::ChangesAction::Stage,
                        Instant::now(),
                    ),
                    input::Intent::Unstage => perform_diff_or_whole_file_action(
                        &mut state,
                        &writer,
                        &dialog_tx,
                        &session,
                        render::ChangesAction::Unstage,
                        Instant::now(),
                    ),
                    input::Intent::Commit => perform_action(
                        &mut state,
                        &writer,
                        &dialog_tx,
                        &session,
                        render::ChangesAction::Commit,
                        Instant::now(),
                    ),
                    input::Intent::Reset => {
                        perform_reset_action(&mut state, &dialog_tx, &session, Instant::now())
                    }
                    input::Intent::Discard => {
                        if matches!(state.view, ViewState::Worktrees { .. }) {
                            perform_worktrees_action(
                                &mut state,
                                &writer,
                                &dialog_tx,
                                &session,
                                &tab_worker,
                                render::WorktreesAction::Remove,
                                Instant::now(),
                            )
                        } else {
                            perform_diff_or_whole_file_action(
                                &mut state,
                                &writer,
                                &dialog_tx,
                                &session,
                                render::ChangesAction::Discard,
                                Instant::now(),
                            )
                        }
                    }
                    input::Intent::ToggleLine => {
                        if matches!(state.view, ViewState::FileDiff { .. }) {
                            state.file_diff.patch.as_mut().is_some_and(|patch| {
                                patch.default_cursor();
                                patch.cursor.is_some_and(|line| patch.toggle_line(line))
                            })
                        } else {
                            false
                        }
                    }
                    input::Intent::SelectHunk => {
                        if let Some(redraw) = perform_conflict_mark_if_selected(
                            &mut state,
                            &writer,
                            &dialog_tx,
                            &session,
                            Instant::now(),
                        ) {
                            redraw
                        } else if matches!(state.view, ViewState::FileDiff { .. }) {
                            state
                                .file_diff
                                .patch
                                .as_mut()
                                .is_some_and(|patch| patch.select_hunk_at_cursor())
                        } else if matches!(state.view, ViewState::Worktrees { .. }) {
                            perform_worktrees_action(
                                &mut state,
                                &writer,
                                &dialog_tx,
                                &session,
                                &tab_worker,
                                render::WorktreesAction::OpenAgentSession,
                                Instant::now(),
                            )
                        } else {
                            false
                        }
                    }
                    input::Intent::Refresh | input::Intent::Wake => {
                        state.bump_generation();
                        true
                    }
                    input::Intent::ScrollUp => {
                        state.scroll_by(-3);
                        true
                    }
                    input::Intent::ScrollDown => {
                        state.scroll_by(3);
                        true
                    }
                    _ => false,
                };
                if redraw {
                    sync_state(own_block.as_deref(), &state);
                    paint(&mut out, &state, sync, theme)?;
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                appearance_probe.poll_timeout(Instant::now());
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break 'serve,
        }
    }
    if let Some(bounds) = layers.poll_save(Instant::now() + layer::SAVE_DEBOUNCE) {
        let _ = layer::save_bounds(&bounds_file, bounds);
    }
    stop.store(true, Ordering::Relaxed);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diff::{DiffKind, DiffLine, FileDiff};
    use rex_explorer_core::git::commit::{
        CommitDetail, CommitPage, GitCommit, SignatureStatus, SignatureValidity,
    };
    use rex_explorer_core::git::diff::{DiffPair, DiffSide};
    use rex_explorer_core::git::repo::{Head, Oid, RepositoryContext};
    use rex_explorer_core::git::status::{ChangeKind, FileChange, GitStatus};
    use std::path::PathBuf;

    fn oid(c: char) -> Oid {
        Oid::new(&c.to_string().repeat(40)).unwrap()
    }

    fn commit_with(c: char, subject: &str) -> GitCommit {
        GitCommit {
            id: oid(c),
            parents: vec![],
            author_name: "Ada".into(),
            author_email: None,
            author_time: 1_704_067_200,
            subject: subject.into(),
            body: None,
        }
    }

    fn test_state() -> GitWorkspaceState {
        let repo = RepositoryContext {
            root: PathBuf::from("/tmp/myrepo"),
            git_dir: PathBuf::from("/tmp/myrepo/.git"),
            head: Head::Branch("main".into()),
            upstream: None,
        };
        GitWorkspaceState::with_view(
            repo,
            ViewState::Changes {
                filter: ChangesFilter::All,
                selected: Some((Side::Unstaged, RepoPath::new("a.rs").unwrap())),
                scroll: 0,
            },
        )
    }

    fn changes_data(status: GitStatus) -> ops::ChangesData {
        ops::ChangesData {
            status,
            head_oid: None,
            conflicts: Vec::new(),
            side_labels: Default::default(),
            submodules: Vec::new(),
        }
    }

    fn status_with_unstaged() -> GitStatus {
        GitStatus {
            staged: vec![],
            unstaged: vec![FileChange {
                path: RepoPath::new("a.rs").unwrap(),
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

    #[test]
    fn paging_uses_terminal_rows_not_columns() {
        // Narrow and tall: rows = 80, columns = 20.
        let size = Some((80, 20));
        assert!(
            list_near_end(size, render::history_list_height, 0, 70),
            "history paging must use the 80 terminal rows"
        );
        assert!(!list_near_end(size, render::history_list_height, 0, 120));
        assert!(
            list_near_end(size, render::branch_compare_list_height, 0, 70),
            "branch compare paging must use the 80 terminal rows"
        );
        assert!(!list_near_end(
            size,
            render::branch_compare_list_height,
            0,
            120
        ));
        let graph_near = 40 + render::graph_list_height(80);
        assert!(
            list_near_end(size, render::graph_list_height, 0, graph_near),
            "graph paging must use the 80 terminal rows"
        );
        assert!(!list_near_end(
            size,
            render::graph_list_height,
            0,
            graph_near + 60
        ));
    }

    #[test]
    fn status_refresh_gating_follows_visibility_and_view() {
        let mut state = test_state();
        assert!(view_needs_status(&state), "Changes needs status");
        assert!(!status_refresh_due(false, true, Duration::from_secs(6)));
        assert!(!status_refresh_due(true, true, Duration::from_secs(4)));
        assert!(status_refresh_due(true, true, Duration::from_secs(5)));

        let worktree_pair = state.pair_for(state::ChangesSide::Unstaged);
        state.push_view(ViewState::FileDiff {
            pair: worktree_pair,
            path: RepoPath::new("a.rs").unwrap(),
            scroll: 0,
        });
        assert!(
            view_needs_status(&state),
            "work-tree File Diff needs status"
        );

        let revision_pair = DiffPair {
            old: DiffSide::Rev(Oid::new(&"a".repeat(40)).unwrap()),
            new: DiffSide::Rev(Oid::new(&"b".repeat(40)).unwrap()),
        };
        state.push_view(ViewState::FileDiff {
            pair: revision_pair,
            path: RepoPath::new("a.rs").unwrap(),
            scroll: 0,
        });
        assert!(
            !view_needs_status(&state),
            "revision File Diff is read-only and needs no status"
        );

        state.push_view(ViewState::Graph {
            selected: None,
            top: 0,
        });
        assert!(!view_needs_status(&state));
        state.push_view(ViewState::Commit {
            id: Oid::new(&"a".repeat(40)).unwrap(),
            selected_file: None,
            scroll: 0,
        });
        assert!(!view_needs_status(&state));
    }

    #[test]
    fn graph_filter_chip_actions_remove_fields_and_clear_all() {
        let mut state = test_state();
        state.view = ViewState::Graph {
            selected: None,
            top: 0,
        };
        state.graph.filter = state::GraphFilter {
            author: Some("Ada".into()),
            paths: vec![
                RepoPath::new("a.rs").unwrap(),
                RepoPath::new("b.rs").unwrap(),
            ],
            pickaxe: Some("needle".into()),
            ..Default::default()
        };
        let generation = state.generation;
        assert!(perform_graph_filter_action(
            &mut state,
            render::GraphFilterAction::RemoveAuthor
        ));
        assert_eq!(state.graph.filter.author, None);
        assert_eq!(state.graph.filter.paths.len(), 2);
        assert_eq!(state.generation, generation + 1);

        assert!(perform_graph_filter_action(
            &mut state,
            render::GraphFilterAction::RemovePath(0)
        ));
        assert_eq!(
            state.graph.filter.paths,
            vec![RepoPath::new("b.rs").unwrap()]
        );
        assert!(!perform_graph_filter_action(
            &mut state,
            render::GraphFilterAction::RemovePath(5)
        ));
        assert_eq!(state.generation, generation + 2);

        assert!(perform_graph_filter_action(
            &mut state,
            render::GraphFilterAction::Clear
        ));
        assert!(!state.graph.filter.is_active());
        assert_eq!(state.generation, generation + 3);
        assert!(!perform_graph_filter_action(
            &mut state,
            render::GraphFilterAction::RemoveAuthor
        ));
    }

    #[test]
    fn graph_path_filter_prefills_the_previous_views_selected_file() {
        let mut state = test_state();
        assert_eq!(
            previous_view_file(&state),
            None,
            "no back entry means no suggested file"
        );
        state.navigate(ViewState::Graph {
            selected: None,
            top: 0,
        });
        assert_eq!(
            previous_view_file(&state),
            Some(RepoPath::new("a.rs").unwrap())
        );

        let mut state = test_state();
        state.back.push(ViewState::Commit {
            id: oid('a'),
            selected_file: Some(RepoPath::new("src/lib.rs").unwrap()),
            scroll: 0,
        });
        state.view = ViewState::Graph {
            selected: None,
            top: 0,
        };
        assert_eq!(
            previous_view_file(&state),
            Some(RepoPath::new("src/lib.rs").unwrap())
        );

        state.back = vec![ViewState::Changes {
            filter: ChangesFilter::All,
            selected: None,
            scroll: 0,
        }];
        assert_eq!(previous_view_file(&state), None);
    }

    #[test]
    fn cancelled_graph_search_stays_paused_until_refresh_or_load_more() {
        let mut state = test_state();
        state.view = ViewState::Graph {
            selected: None,
            top: 0,
        };
        state.generation = 2;
        state.graph.generation = Some(2);
        state.graph.has_more = true;
        state.graph.commits = vec![commit_with('a', "A")];
        state.graph.paused = true;
        assert_eq!(
            graph_want_skip(&state, Some((24, 80))),
            None,
            "a cancelled search must not auto-retry load-more"
        );
        assert!(resume_graph_load_more(&mut state));
        assert_eq!(
            graph_want_skip(&state, Some((24, 80))),
            Some(1),
            "Load more resumes from the loaded commit count"
        );

        state.graph.retry_load_more = false;
        state.graph.paused = true;
        state.graph.paused_at = Some(2);
        state.graph.cancelled = true;
        sync_graph_generation(&mut state);
        assert!(
            state.graph.paused,
            "the cancelled generation keeps the latch"
        );
        state.bump_generation();
        sync_graph_generation(&mut state);
        assert!(!state.graph.paused, "refresh clears the cancel latch");
        assert_eq!(state.graph.paused_at, None);
        assert_eq!(
            graph_want_skip(&state, Some((24, 80))),
            Some(0),
            "refresh reloads the first page"
        );
    }

    #[test]
    fn graph_search_selects_next_and_reports_not_found() {
        let mut state = test_state();
        state.view = ViewState::Graph {
            selected: None,
            top: 0,
        };
        let page = CommitPage {
            commits: vec![commit_with('a', "first page unrelated")],
            refs: vec![],
            head: None,
            has_more: true,
            simplified: false,
        };
        state.graph.apply_page(state.generation, 0, page, false);
        let now = Instant::now();
        state.graph_search = Some(crate::git_workspace::state::GraphSearch {
            query: "needle".into(),
            pending: false,
            cursor: None,
            needs_resolve: true,
        });
        assert!(!advance_graph_search(&mut state, true, now));
        assert!(
            state.graph_search.as_ref().unwrap().pending,
            "no hit yet -> load more pages"
        );
        let page = CommitPage {
            commits: vec![
                commit_with('b', "needle one"),
                commit_with('c', "needle two"),
            ],
            refs: vec![],
            head: None,
            has_more: false,
            simplified: false,
        };
        state.graph.apply_page(state.generation, 1, page, false);
        assert!(advance_graph_search(&mut state, true, now));
        assert_eq!(
            state.selected_graph_commit().map(|c| c.id.clone()),
            Some(oid('b'))
        );
        assert!(advance_graph_search(&mut state, false, now));
        assert_eq!(
            state.selected_graph_commit().map(|c| c.id.clone()),
            Some(oid('c'))
        );
        assert!(
            advance_graph_search(&mut state, false, now),
            "next wraps to the first match"
        );
        assert_eq!(
            state.selected_graph_commit().map(|c| c.id.clone()),
            Some(oid('b'))
        );

        state.graph_search = Some(crate::git_workspace::state::GraphSearch {
            query: "does-not-exist".into(),
            pending: false,
            cursor: None,
            needs_resolve: true,
        });
        assert!(!advance_graph_search(&mut state, true, now));
        let notice = state.op.last_result.as_ref().expect("not-found notice");
        assert!(!notice.ok);
        assert!(notice.message.contains("no commit matches"), "{notice:?}");
    }

    #[test]
    fn graph_detail_diff_back_back_restores_selection_and_scroll() {
        let oid = |c: char| Oid::new(&c.to_string().repeat(40)).unwrap();
        let mut state = test_state();
        state.view = ViewState::Graph {
            selected: Some(oid('c')),
            top: 7,
        };
        let mut commit = commit_with('c', "Commit C");
        commit.id = oid('c');
        commit.parents = vec![oid('b'), oid('a')];
        let change = FileChange {
            path: RepoPath::new("a.rs").unwrap(),
            old_path: None,
            kind: ChangeKind::Modified,
            additions: Some(1),
            deletions: Some(0),
            binary: false,
            submodule: false,
            submodule_commit_changed: false,
        };
        state.graph.apply_page(
            state.generation,
            0,
            CommitPage {
                commits: vec![commit.clone()],
                refs: vec![],
                head: Some(oid('c')),
                has_more: false,
                simplified: false,
            },
            false,
        );
        state.view = ViewState::Graph {
            selected: Some(oid('c')),
            top: 7,
        };
        let clipboard = ops::ClipboardWorker::spawn_with(|_| true);
        // Graph -> Detail (Open details pushes the Graph view).
        assert!(perform_graph_action(
            &mut state,
            render::GraphAction::OpenDetails,
            &clipboard
        ));
        assert!(matches!(
            &state.view,
            ViewState::Commit { id, .. } if id == &oid('c')
        ));
        state.apply_commit_detail(
            CommitDetail {
                commit,
                files: vec![change],
            },
            vec![],
            state.generation,
        );
        if let ViewState::Commit { scroll, .. } = &mut state.view {
            *scroll = 3;
        }
        // Detail -> File Diff (Open diff pushes Detail).
        assert!(perform_commit_action(
            &mut state,
            render::CommitAction::OpenDiff,
            &clipboard
        ));
        assert!(matches!(&state.view, ViewState::FileDiff { .. }));
        assert!(state.back());
        assert!(matches!(
            &state.view,
            ViewState::Commit { id, selected_file: Some(_), scroll: 3 }
                if id == &oid('c')
        ));
        assert!(state.back());
        assert!(matches!(
            &state.view,
            ViewState::Graph { selected: Some(selected), top: 7 }
                if *selected == oid('c')
        ));
    }

    #[test]
    fn parent_links_push_detail_and_back_returns_to_child() {
        let oid = |c: char| Oid::new(&c.to_string().repeat(40)).unwrap();
        let mut state = test_state();
        let mut child = commit_with('c', "Child");
        child.id = oid('c');
        child.parents = vec![oid('b'), oid('a')];
        state.view = ViewState::Commit {
            id: oid('c'),
            selected_file: Some(RepoPath::new("a.rs").unwrap()),
            scroll: 2,
        };
        state.apply_commit_detail(
            CommitDetail {
                commit: child,
                files: vec![],
            },
            vec![],
            state.generation,
        );
        let clipboard = ops::ClipboardWorker::spawn_with(|_| true);
        assert!(perform_commit_action(
            &mut state,
            render::CommitAction::Parent(0),
            &clipboard
        ));
        assert!(matches!(
            &state.view,
            ViewState::Commit { id, .. } if id == &oid('b')
        ));
        assert!(state.back());
        assert!(matches!(
            &state.view,
            ViewState::Commit { id, scroll: 2, .. } if id == &oid('c')
        ));
    }

    #[test]
    fn copy_sha_runs_on_the_clipboard_worker_and_notifies_later() {
        let oid = |c: char| Oid::new(&c.to_string().repeat(40)).unwrap();
        let mut state = test_state();
        let mut commit = commit_with('c', "Commit C");
        commit.id = oid('c');
        state.view = ViewState::Commit {
            id: oid('c'),
            selected_file: None,
            scroll: 0,
        };
        state.apply_commit_detail(
            CommitDetail {
                commit,
                files: vec![],
            },
            vec![],
            1,
        );
        let clipboard = ops::ClipboardWorker::spawn_with(|_| {
            std::thread::sleep(Duration::from_millis(250));
            true
        });
        let started = Instant::now();
        assert!(!perform_commit_action(
            &mut state,
            render::CommitAction::CopySha,
            &clipboard,
        ));
        assert!(
            started.elapsed() < Duration::from_millis(100),
            "Copy SHA must return without waiting for the clipboard helper"
        );
        assert!(
            state.op.last_result.is_none(),
            "notice arrives after the worker finishes"
        );
        let deadline = Instant::now() + Duration::from_secs(2);
        let notice = loop {
            if let Some(notice) = clipboard.try_recv() {
                break notice;
            }
            assert!(Instant::now() < deadline, "clipboard worker result");
            std::thread::sleep(Duration::from_millis(10));
        };
        let short: String = oid('c').as_str().chars().take(7).collect();
        assert_eq!(notice.message, format!("copied {short}"));
    }

    #[test]
    fn navigate_targets_map_to_graph_and_commit_views() {
        let graph = view_for_target(&socket::NavigateTarget::Graph { selected: None });
        assert!(matches!(
            graph,
            ViewState::Graph {
                selected: None,
                top: 0
            }
        ));
        let commit = view_for_target(&socket::NavigateTarget::Commit {
            id: Oid::new(&"a".repeat(40)).unwrap(),
        });
        assert!(matches!(
            commit,
            ViewState::Commit {
                selected_file: None,
                scroll: 0,
                ..
            }
        ));
    }

    #[test]
    fn tag_navigation_maps_commit_view_and_pending_action() {
        let sha = Oid::new(&"b".repeat(40)).unwrap();
        let view = view_for_target(&socket::NavigateTarget::Tag {
            name: "v1.0".to_string(),
            target: sha.clone(),
            action: super::tag_action::TagAction::Push,
        });
        assert!(matches!(&view, ViewState::Commit { id, .. } if id == &sha));
        let mut state = test_state();
        let mut stamp = None;
        let nav = socket::NavigateRequest {
            repo: state.repo.clone(),
            target: socket::NavigateTarget::Tag {
                name: "v1.0".to_string(),
                target: sha.clone(),
                action: super::tag_action::TagAction::Delete,
            },
        };
        assert!(apply_navigate(&mut state, nav, &mut stamp).is_none());
        assert!(matches!(
            &state.view,
            ViewState::Commit { id, .. } if id == &sha
        ));
        assert_eq!(
            state
                .pending_tag_action
                .as_ref()
                .map(|pending| (pending.name.as_str(), pending.action)),
            Some(("v1.0", super::tag_action::TagAction::Delete))
        );
        let away = socket::NavigateRequest {
            repo: state.repo.clone(),
            target: socket::NavigateTarget::Changes {
                file: None,
                side: Side::Unstaged,
            },
        };
        apply_navigate(&mut state, away, &mut stamp);
        assert!(state.pending_tag_action.is_none());
    }

    #[test]
    fn add_ignore_navigation_keeps_current_view_and_switches_repo_only() {
        let mut state = test_state();
        state.view = ViewState::Graph {
            selected: None,
            top: 0,
        };
        let mut stamp = None;
        let same_repo = socket::NavigateRequest {
            repo: state.repo.clone(),
            target: socket::NavigateTarget::AddIgnore {
                path: RepoPath::new("a.txt").unwrap(),
                kind: rex_explorer_core::git::ignore::IgnoreKind::File,
                target: rex_explorer_core::git::ignore::IgnoreTarget::RepoGitignore,
            },
        };
        assert!(apply_navigate(&mut state, same_repo, &mut stamp).is_none());
        assert!(matches!(state.view, ViewState::Graph { .. }));

        let other_repo = RepositoryContext {
            root: PathBuf::from("/tmp/ignore-repo"),
            git_dir: PathBuf::from("/tmp/ignore-repo/.git"),
            head: Head::Branch("main".into()),
            upstream: None,
        };
        let other = socket::NavigateRequest {
            repo: other_repo.clone(),
            target: socket::NavigateTarget::AddIgnore {
                path: RepoPath::new("a.txt").unwrap(),
                kind: rex_explorer_core::git::ignore::IgnoreKind::Extension,
                target: rex_explorer_core::git::ignore::IgnoreTarget::InfoExclude,
            },
        };
        assert!(apply_navigate(&mut state, other, &mut stamp).is_none());
        assert_eq!(state.repo.root, other_repo.root);
    }

    #[test]
    fn stash_navigation_maps_view_and_pending_action() {
        let sha = Oid::new(&"a".repeat(40)).unwrap();
        let view = view_for_target(&socket::NavigateTarget::Stash {
            index: 1,
            sha: sha.clone(),
            action: None,
        });
        assert!(matches!(view, ViewState::Stash { index: 1, .. }));
        let mut state = test_state();
        let mut stamp = None;
        let nav = socket::NavigateRequest {
            repo: state.repo.clone(),
            target: socket::NavigateTarget::Stash {
                index: 1,
                sha: sha.clone(),
                action: Some(super::stash_action::StashAction::Pop),
            },
        };
        assert!(apply_navigate(&mut state, nav, &mut stamp).is_none());
        assert!(matches!(state.view, ViewState::Stash { index: 1, .. }));
        assert_eq!(
            state
                .pending_stash_action
                .as_ref()
                .map(|pending| pending.action),
            Some(super::stash_action::StashAction::Pop)
        );
        let away = socket::NavigateRequest {
            repo: state.repo.clone(),
            target: socket::NavigateTarget::Changes {
                file: None,
                side: Side::Unstaged,
            },
        };
        apply_navigate(&mut state, away, &mut stamp);
        assert!(state.pending_stash_action.is_none());
    }

    #[test]
    fn begin_diff_request_clears_the_previous_file_only_for_a_new_target() {
        let mut state = test_state();
        let pair = state.pair_for(state::ChangesSide::Unstaged);
        state.file_diff.file = Some(FileDiff {
            rel: "a.rs".into(),
            old_rel: None,
            lines: vec![DiffLine {
                kind: DiffKind::Added,
                old_no: None,
                new_no: Some(1),
                text: "old-content".into(),
            }],
            additions: 1,
            deletions: 0,
        });
        state.file_diff.pair = Some(pair.clone());
        state.file_diff.path = Some(RepoPath::new("a.rs").unwrap());
        let old_key = DiffKey {
            generation: 1,
            pair: pair.clone(),
            path: RepoPath::new("a.rs").unwrap(),
            old_path: None,
            side: None,
            context: Some(3),
            owner: DiffOwner::FileDiff,
        };
        let new_key = DiffKey {
            generation: 2,
            pair: pair.clone(),
            path: RepoPath::new("b.rs").unwrap(),
            old_path: None,
            side: None,
            context: Some(3),
            owner: DiffOwner::FileDiff,
        };
        begin_diff_request(&mut state, Some(&old_key), &new_key);
        assert!(state.file_diff.file.is_none(), "previous file cleared");
        assert!(state.file_diff.pair.is_none());
        assert!(state.file_diff.path.is_none());
        assert!(state.file_diff.loading);

        // Same file, new generation: keep showing the file while reloading.
        state.file_diff.file = Some(FileDiff {
            rel: "b.rs".into(),
            old_rel: None,
            lines: vec![],
            additions: 0,
            deletions: 0,
        });
        state.file_diff.pair = Some(pair.clone());
        state.file_diff.path = Some(RepoPath::new("b.rs").unwrap());
        let reload = DiffKey {
            generation: 3,
            pair: pair.clone(),
            path: RepoPath::new("b.rs").unwrap(),
            old_path: None,
            side: None,
            context: Some(3),
            owner: DiffOwner::FileDiff,
        };
        begin_diff_request(&mut state, Some(&new_key), &reload);
        assert!(state.file_diff.file.is_some(), "same target keeps content");
        assert!(state.file_diff.loading);
    }

    #[test]
    fn stale_changes_results_are_dropped() {
        let mut state = test_state();
        let root = state.repo.root.clone();
        let generation = state.generation;
        let old = apply_changes_result(
            &mut state,
            99,
            &root,
            Ok(changes_data(status_with_unstaged())),
        );
        assert!(!old, "old generation dropped");
        assert!(state.changes.status.is_none());

        let wrong_repo = apply_changes_result(
            &mut state,
            generation,
            Path::new("/tmp/other"),
            Ok(changes_data(status_with_unstaged())),
        );
        assert!(!wrong_repo, "wrong repo dropped");

        let applied = apply_changes_result(
            &mut state,
            generation,
            &root,
            Ok(changes_data(status_with_unstaged())),
        );
        assert!(applied);
        assert_eq!(state.changes.status.as_ref().unwrap().unstaged.len(), 1);

        // A failed query keeps the last good data and records the error.
        let failed = apply_changes_result(
            &mut state,
            generation,
            &root,
            Err("status timed out".into()),
        );
        assert!(failed);
        assert_eq!(state.changes.error.as_deref(), Some("status timed out"));
        assert!(state.changes.status.is_some(), "last good data kept");
    }

    #[test]
    fn signature_cache_ignores_generation_bumps() {
        let mut state = test_state();
        let target = oid('a');
        state.commit.signature = state::SignatureState {
            oid: Some(target.clone()),
            loading: false,
            status: Some(SignatureStatus {
                validity: SignatureValidity::Good,
                ..Default::default()
            }),
            generation: Some(state.generation),
        };
        assert!(signature_cached(&state, &target));
        state.bump_generation();
        assert!(
            signature_cached(&state, &target),
            "generation bumps must not re-verify an immutable commit"
        );
        assert!(!signature_cached(&state, &oid('b')));
        state.commit.signature.status = None;
        assert!(!signature_cached(&state, &target));
    }

    fn changes_view() -> ViewState {
        ViewState::Changes {
            filter: ChangesFilter::All,
            selected: None,
            scroll: 0,
        }
    }

    #[test]
    fn leaving_graph_view_cancels_the_in_flight_filtered_page() {
        let mut state = test_state();
        state.graph.filter.author = Some("Ada".into());
        state.view = ViewState::Graph {
            selected: None,
            top: 0,
        };
        state.graph.loading = true;
        let token = CancelToken::new();
        state.graph.cancel = Some(token.clone());
        let mut submitted = Some((state.generation, 0));
        cancel_graph_when_hidden(&mut state, &mut submitted);
        assert!(!token.is_cancelled(), "still on Graph must keep the read");
        assert!(submitted.is_some());

        state.view = changes_view();
        cancel_graph_when_hidden(&mut state, &mut submitted);
        assert!(token.is_cancelled(), "leaving Graph must cancel the read");
        assert!(state.graph.hidden_cancel);
        assert!(
            submitted.is_some(),
            "keep the submitted slot until the cancelled result arrives"
        );
        assert!(!state.graph.loading);
        assert!(!state.graph.loading_more);
    }

    #[test]
    fn leaving_graph_keeps_an_unfiltered_page_running() {
        let mut state = test_state();
        state.view = ViewState::Graph {
            selected: None,
            top: 0,
        };
        state.graph.loading = true;
        let token = CancelToken::new();
        state.graph.cancel = Some(token.clone());
        let mut submitted = Some((state.generation, 0));

        state.view = changes_view();
        cancel_graph_when_hidden(&mut state, &mut submitted);
        assert!(
            !token.is_cancelled(),
            "unfiltered pages are fast and must be left to finish"
        );
        assert!(submitted.is_some());
        assert!(!state.graph.hidden_cancel);
        assert!(state.graph.loading);
    }

    #[test]
    fn hidden_cancel_during_first_page_reloads_on_return() {
        let mut state = test_state();
        let generation = state.generation;
        let repo_root = state.repo.root.clone();
        state.graph.filter.author = Some("Ada".into());
        state.view = ViewState::Graph {
            selected: None,
            top: 0,
        };
        state.graph.loading = true;
        let token = CancelToken::new();
        state.graph.cancel = Some(token.clone());
        let mut submitted = Some((generation, 0));

        state.view = changes_view();
        cancel_graph_when_hidden(&mut state, &mut submitted);
        assert!(token.is_cancelled());
        assert!(apply_graph_page_result(
            &mut state,
            &mut submitted,
            generation,
            &repo_root,
            0,
            Err(ops::GraphPageError::Cancelled),
        ));
        assert!(submitted.is_none());
        assert!(
            !state.graph.paused,
            "hidden cancel must not pause the search"
        );
        assert!(
            !state.graph.cancelled,
            "hidden cancel must not show Search cancelled"
        );
        assert_eq!(
            state.graph.generation, None,
            "a cancelled first page must not latch its generation"
        );
        assert!(!state.graph.loading);

        state.view = ViewState::Graph {
            selected: None,
            top: 0,
        };
        assert_eq!(
            graph_want_skip(&state, Some((24, 80))),
            Some(0),
            "returning to Graph reloads the first page"
        );
    }

    #[test]
    fn hidden_cancel_during_load_more_resumes_paging_on_return() {
        let mut state = test_state();
        let generation = state.generation;
        let repo_root = state.repo.root.clone();
        state.graph.filter.author = Some("Ada".into());
        state.graph.apply_page(
            generation,
            0,
            CommitPage {
                commits: vec![commit_with('a', "A")],
                refs: vec![],
                head: None,
                has_more: true,
                simplified: false,
            },
            false,
        );
        assert_eq!(state.graph.generation, Some(generation));
        state.view = ViewState::Graph {
            selected: None,
            top: 0,
        };
        state.graph.loading_more = true;
        let token = CancelToken::new();
        state.graph.cancel = Some(token.clone());
        let mut submitted = Some((generation, 1));

        state.view = changes_view();
        cancel_graph_when_hidden(&mut state, &mut submitted);
        assert!(token.is_cancelled());
        assert!(!state.graph.loading_more);
        assert!(apply_graph_page_result(
            &mut state,
            &mut submitted,
            generation,
            &repo_root,
            1,
            Err(ops::GraphPageError::Cancelled),
        ));
        assert!(submitted.is_none());
        assert!(!state.graph.paused);
        assert!(!state.graph.cancelled);
        assert_eq!(state.graph.generation, Some(generation));
        assert!(state.graph.has_more);

        state.view = ViewState::Graph {
            selected: None,
            top: 0,
        };
        assert_eq!(
            graph_want_skip(&state, Some((24, 80))),
            Some(1),
            "returning to Graph continues paging from the loaded commit count"
        );
    }

    #[test]
    fn user_cancelled_first_page_stays_paused_until_filter_change() {
        let mut state = test_state();
        let generation = state.generation;
        let repo_root = state.repo.root.clone();
        state.view = ViewState::Graph {
            selected: None,
            top: 0,
        };
        state.graph.filter.author = Some("Ada".into());
        state.graph.loading = true;
        let token = CancelToken::new();
        state.graph.cancel = Some(token.clone());
        let mut submitted = Some((generation, 0));

        assert!(cancel_graph_search(&mut state));
        assert!(apply_graph_page_result(
            &mut state,
            &mut submitted,
            generation,
            &repo_root,
            0,
            Err(ops::GraphPageError::Cancelled),
        ));
        assert_eq!(state.graph.generation, None);
        assert_eq!(state.graph.paused_at, Some(generation));

        for _ in 0..3 {
            sync_graph_generation(&mut state);
            assert!(
                state.graph.paused,
                "loop steps must keep the user cancel latched"
            );
            assert_eq!(
                graph_want_skip(&state, Some((24, 80))),
                None,
                "a cancelled first page must not resubmit the search"
            );
        }

        let mut filter = state.graph.filter.clone();
        filter.author = Some("Grace".into());
        assert!(state.set_graph_filter(filter));
        sync_graph_generation(&mut state);
        assert!(!state.graph.paused);
        assert_eq!(
            graph_want_skip(&state, Some((24, 80))),
            Some(0),
            "changing the filter starts a fresh search"
        );
    }

    #[test]
    fn user_cancel_marks_search_cancelled_without_latching_generation() {
        let mut state = test_state();
        let generation = state.generation;
        let repo_root = state.repo.root.clone();
        state.graph.filter.author = Some("Ada".into());
        state.graph.loading = true;
        let token = CancelToken::new();
        state.graph.cancel = Some(token.clone());
        let mut submitted = Some((generation, 0));

        assert!(cancel_graph_search(&mut state));
        assert!(token.is_cancelled());
        assert!(apply_graph_page_result(
            &mut state,
            &mut submitted,
            generation,
            &repo_root,
            0,
            Err(ops::GraphPageError::Cancelled),
        ));
        assert!(submitted.is_none());
        assert!(state.graph.paused);
        assert_eq!(state.graph.paused_at, Some(generation));
        assert!(state.graph.cancelled);
        assert_eq!(
            state.graph.generation, None,
            "a cancelled first page must not latch its generation"
        );
        assert!(!state.graph.loading);
    }

    #[test]
    fn leaving_blame_view_cancels_pending_request() {
        let mut state = test_state();
        let path = RepoPath::new("a.rs").unwrap();
        state.view = ViewState::Blame {
            path: path.clone(),
            rev: None,
            selected_line: None,
            scroll: 0,
        };
        state.blame = state::BlameState {
            path: Some(path.clone()),
            rev: None,
            loading: true,
            ..Default::default()
        };
        let token = CancelToken::new();
        let mut submitted = Some((state.generation, None, path));
        let mut cancel = Some(token.clone());
        let reader = ops::GitReader::spawn();
        assert!(
            !drive_blame_query(&mut state, &reader, &mut submitted, &mut cancel),
            "an already-submitted blame query needs no new request"
        );
        assert!(!token.is_cancelled());
        assert!(submitted.is_some());

        state.view = ViewState::Changes {
            filter: ChangesFilter::All,
            selected: None,
            scroll: 0,
        };
        assert!(!drive_blame_query(
            &mut state,
            &reader,
            &mut submitted,
            &mut cancel
        ));
        assert!(
            token.is_cancelled(),
            "leaving the Blame view must cancel the in-flight request"
        );
        assert!(submitted.is_none());
        assert!(cancel.is_none());
        assert!(!state.blame.loading);
        assert!(state.blame.data.is_none());
    }

    #[test]
    fn new_blame_request_cancels_the_previous_one() {
        let mut state = test_state();
        let old_path = RepoPath::new("a.rs").unwrap();
        let new_path = RepoPath::new("b.rs").unwrap();
        state.view = ViewState::Blame {
            path: new_path.clone(),
            rev: Some(oid('b')),
            selected_line: None,
            scroll: 0,
        };
        state.blame = state::BlameState {
            path: Some(old_path.clone()),
            rev: Some(oid('a')),
            loading: true,
            generation: Some(state.generation),
            ..Default::default()
        };
        let token = CancelToken::new();
        let mut submitted = Some((state.generation, Some(oid('a')), old_path));
        let mut cancel = Some(token.clone());
        let reader = ops::GitReader::spawn();
        assert!(drive_blame_query(
            &mut state,
            &reader,
            &mut submitted,
            &mut cancel
        ));
        assert!(
            token.is_cancelled(),
            "a new blame request must cancel the previous one"
        );
        assert_eq!(
            submitted,
            Some((state.generation, Some(oid('b')), new_path))
        );
        assert!(
            cancel.as_ref().is_some_and(|token| !token.is_cancelled()),
            "the new request gets a fresh cancel token"
        );
    }

    #[test]
    fn dropped_page_results_clear_loading_more_so_paging_recovers() {
        let mut state = test_state();
        let root = state.repo.root.clone();
        let generation = state.generation;
        let base = "main".to_string();
        let target = "feature".to_string();
        let data = BranchCompare {
            base: oid('a'),
            target: oid('b'),
            base_label: base.clone(),
            target_label: target.clone(),
            ahead: 0,
            behind: 0,
            merge_base: Some(oid('c')),
            merge_base_changes: Some(vec![]),
            direct_changes: vec![],
            target_only: vec![],
            base_only: vec![],
            target_only_has_more: true,
            base_only_has_more: false,
        };
        state.branch_compare.base = Some(base.clone());
        state.branch_compare.target = Some(target.clone());
        state.branch_compare.loading_more = true;
        assert!(
            !apply_branch_compare_result(
                &mut state,
                generation,
                &root,
                &base,
                &target,
                1,
                Ok(data),
            ),
            "result for a view no longer on top is dropped"
        );
        assert!(
            !state.branch_compare.loading_more,
            "dropped branch-compare page must clear loading_more"
        );

        let path = RepoPath::new("a.rs").unwrap();
        state.history.path = Some(path.clone());
        state.history.loading_more = true;
        assert!(
            !apply_file_history_result(
                &mut state,
                generation,
                &root,
                &path,
                1,
                Ok(FileHistoryPage {
                    entries: vec![],
                    has_more: true,
                }),
            ),
            "history page for a view no longer on top is dropped"
        );
        assert!(
            !state.history.loading_more,
            "dropped history page must clear loading_more"
        );
    }

    #[test]
    fn submit_resize_reports_rex_errors_in_resize_finished() {
        use std::sync::mpsc;

        struct FailingRex;
        impl layer::RexLayer for FailingRex {
            fn session_view(&self, _: &str) -> Result<serde_json::Value> {
                Err(anyhow::anyhow!("unused"))
            }
            fn block_size(&self, _: &str, _: &str) -> Result<(usize, usize)> {
                Err(anyhow::anyhow!("unused"))
            }
            fn resize_layer(&self, _: &str, _: &str, _: layer::Bounds) -> Result<()> {
                Err(anyhow::anyhow!("rex denied the move"))
            }
            fn set_layer_state(
                &self,
                _: &str,
                _: &str,
                _: layer::LayerState,
                _: bool,
            ) -> Result<()> {
                Err(anyhow::anyhow!("unused"))
            }
            fn close_layer(&self, _: &str, _: &str) -> Result<()> {
                Err(anyhow::anyhow!("unused"))
            }
            fn spawn_events(
                &self,
                _: &str,
                _: &str,
                _: mpsc::Sender<layer::LayerEvent>,
            ) -> Option<Box<dyn layer::LayerEventStream>> {
                None
            }
        }

        let (tx, rx) = mpsc::channel();
        submit_resize(
            Arc::new(FailingRex),
            "session:s".into(),
            "layer:git".into(),
            layer::DEFAULT_BOUNDS,
            tx,
        );
        match rx.recv_timeout(Duration::from_secs(2)).unwrap() {
            layer::LayerEvent::ResizeFinished(result) => {
                assert_eq!(result, Err("rex denied the move".to_string()));
            }
            other => panic!("expected ResizeFinished, got {other:?}"),
        }
    }

    #[test]
    fn queued_key_and_click_after_a_resize_drain_are_handled_once_in_order() {
        use crate::mouse::{Click, Key, PanelInput, Scroll};

        let (tx, rx) = std::sync::mpsc::channel();
        tx.send(PanelInput::Drag(Click { row: 1, col: 5 })).unwrap();
        tx.send(PanelInput::Key(Key::Char('q'))).unwrap();
        tx.send(PanelInput::Click(Click { row: 3, col: 2 }))
            .unwrap();
        tx.send(PanelInput::Hover(Click { row: 4, col: 1 }))
            .unwrap();
        tx.send(PanelInput::Scroll(Scroll::Down)).unwrap();
        tx.send(PanelInput::Release).unwrap();
        tx.send(PanelInput::Click(Click { row: 1, col: 70 }))
            .unwrap();
        tx.send(PanelInput::Focus(true)).unwrap();
        tx.send(PanelInput::Key(Key::Char('r'))).unwrap();

        let mut queued = std::collections::VecDeque::new();
        let (drained, end_reason) = drain_resize_inputs(&rx, &mut queued);
        assert_eq!(drained, 2, "drag and hover are motion");
        assert_eq!(end_reason, Some("release"));
        assert_eq!(
            queued.iter().copied().collect::<Vec<_>>(),
            vec![
                PanelInput::Key(Key::Char('q')),
                PanelInput::Click(Click { row: 3, col: 2 }),
                PanelInput::Scroll(Scroll::Down),
                PanelInput::Click(Click { row: 1, col: 70 }),
                PanelInput::Focus(true),
                PanelInput::Key(Key::Char('r')),
            ]
        );

        // A later tty input waits behind the queued ones; each is returned once.
        tx.send(PanelInput::Key(Key::Char('n'))).unwrap();
        let mut handled = Vec::new();
        while let Ok(input) = next_input(&mut queued, &rx, Duration::from_millis(10)) {
            handled.push(input);
        }
        assert_eq!(
            handled,
            vec![
                PanelInput::Key(Key::Char('q')),
                PanelInput::Click(Click { row: 3, col: 2 }),
                PanelInput::Scroll(Scroll::Down),
                PanelInput::Click(Click { row: 1, col: 70 }),
                PanelInput::Focus(true),
                PanelInput::Key(Key::Char('r')),
                PanelInput::Key(Key::Char('n')),
            ]
        );
    }

    #[test]
    fn stale_or_mismatched_diff_results_are_dropped() {
        let mut state = test_state();
        state.changes.status = Some(status_with_unstaged());
        let root = state.repo.root.clone();
        let generation = state.generation;
        let pair = state.pair_for(state::ChangesSide::Unstaged);
        let path = RepoPath::new("a.rs").unwrap();
        let diff = FileDiff {
            rel: "a.rs".into(),
            old_rel: None,
            lines: vec![DiffLine {
                kind: DiffKind::Added,
                old_no: None,
                new_no: Some(1),
                text: "x".into(),
            }],
            additions: 1,
            deletions: 0,
        };
        assert!(
            !apply_diff_result(
                &mut state,
                42,
                &root,
                &pair,
                &path,
                DiffOwner::ChangesPreview,
                Ok(crate::diff::DiffLoad {
                    file: Some(diff.clone()),
                    patch: None,
                })
            ),
            "stale generation dropped"
        );
        let wrong_pair = DiffPair {
            old: DiffSide::Empty,
            new: DiffSide::WorkTree,
        };
        assert!(
            !apply_diff_result(
                &mut state,
                generation,
                &root,
                &wrong_pair,
                &path,
                DiffOwner::ChangesPreview,
                Ok(crate::diff::DiffLoad {
                    file: Some(diff.clone()),
                    patch: None,
                })
            ),
            "pair that does not match the selection is dropped"
        );
        assert!(apply_diff_result(
            &mut state,
            generation,
            &root,
            &pair,
            &path,
            DiffOwner::ChangesPreview,
            Ok(crate::diff::DiffLoad {
                file: Some(diff),
                patch: None,
            })
        ));
        assert!(state.changes.preview.file.is_some());
    }

    #[test]
    fn worktree_remove_navigation_selects_path_and_queues_repo_switch_in_dialog() {
        let mut state = test_state();
        let target = PathBuf::from("/tmp/myrepo-feat");
        let nav = socket::NavigateRequest {
            repo: state.repo.clone(),
            target: socket::NavigateTarget::Worktrees {
                path: Some(target.clone()),
                action: Some(socket::WorktreeTargetAction::Remove),
            },
        };
        assert!(!should_queue_navigate(false, &state.repo.root, &nav));
        assert!(!should_queue_navigate(true, &state.repo.root, &nav));
        let mut other = nav.clone();
        other.repo.root = PathBuf::from("/tmp/other");
        assert!(should_queue_navigate(true, &state.repo.root, &other));
        assert!(!should_queue_navigate(false, &state.repo.root, &other));

        let mut stamp = None;
        let pending = apply_navigate(&mut state, nav, &mut stamp);
        assert_eq!(pending, Some(PendingWorktreeAction::Remove(target.clone())));
        assert_eq!(
            state.view,
            ViewState::Worktrees {
                selected: Some(target),
                scroll: 0,
            }
        );
    }

    #[test]
    fn navigating_away_and_back_clears_pending_worktree_action() {
        let mut state = test_state();
        let target = PathBuf::from("/tmp/myrepo-feat");
        let mut stamp = None;
        let mut pending = None;
        let remove_nav = socket::NavigateRequest {
            repo: state.repo.clone(),
            target: socket::NavigateTarget::Worktrees {
                path: Some(target.clone()),
                action: Some(socket::WorktreeTargetAction::Remove),
            },
        };
        apply_navigate_with_pending_worktree(
            &mut state,
            remove_nav.clone(),
            &mut stamp,
            &mut pending,
        );
        assert_eq!(pending, Some(PendingWorktreeAction::Remove(target.clone())));

        let away = socket::NavigateRequest {
            repo: state.repo.clone(),
            target: socket::NavigateTarget::Changes {
                file: None,
                side: Side::Unstaged,
            },
        };
        apply_navigate_with_pending_worktree(&mut state, away, &mut stamp, &mut pending);
        let back = socket::NavigateRequest {
            repo: state.repo.clone(),
            target: socket::NavigateTarget::Worktrees {
                path: None,
                action: None,
            },
        };
        apply_navigate_with_pending_worktree(&mut state, back, &mut stamp, &mut pending);
        assert_eq!(
            pending, None,
            "navigating away and back must not leave a stray remove confirmation"
        );

        // Leaving the Worktrees view through a UI action clears it too.
        apply_navigate_with_pending_worktree(&mut state, remove_nav, &mut stamp, &mut pending);
        assert_eq!(pending, Some(PendingWorktreeAction::Remove(target)));
        state.navigate(ViewState::Changes {
            filter: ChangesFilter::All,
            selected: None,
            scroll: 0,
        });
        clear_pending_worktree_outside_worktrees(&state, &mut pending);
        assert_eq!(pending, None, "leaving the Worktrees view clears it");

        let new_nav = socket::NavigateRequest {
            repo: state.repo.clone(),
            target: socket::NavigateTarget::Worktrees {
                path: None,
                action: Some(socket::WorktreeTargetAction::New),
            },
        };
        apply_navigate_with_pending_worktree(&mut state, new_nav, &mut stamp, &mut pending);
        assert_eq!(pending, Some(PendingWorktreeAction::New));
        state.navigate(ViewState::Changes {
            filter: ChangesFilter::All,
            selected: None,
            scroll: 0,
        });
        clear_pending_worktree_outside_worktrees(&state, &mut pending);
        assert_eq!(pending, None, "leaving clears a pending New worktree");
    }

    #[test]
    fn worktrees_switch_action_switches_repository_and_clears_back_stack() {
        let available = std::process::Command::new("git")
            .arg("--version")
            .output()
            .map(|out| out.status.success())
            .unwrap_or(false);
        if !available {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("repo");
        std::fs::create_dir_all(&root).unwrap();
        let git = |dir: &Path, args: &[&str]| {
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
            assert!(out.status.success(), "git {args:?}: {out:?}");
        };
        git(&root, &["init", "-q", "-b", "main"]);
        std::fs::write(root.join("a.txt"), "a\n").unwrap();
        git(&root, &["add", "a.txt"]);
        git(&root, &["commit", "-q", "-m", "init"]);
        let main_ctx = discover(&root).unwrap();
        let linked = tmp.path().join("linked");
        rex_explorer_core::git::worktree::add_worktree(
            &main_ctx,
            &linked,
            rex_explorer_core::git::worktree::NewWorktree::NewBranch("linked".into()),
        )
        .unwrap();
        let linked_ctx = discover(&linked).unwrap();

        let mut state = GitWorkspaceState::with_view(
            main_ctx.clone(),
            ViewState::Worktrees {
                selected: Some(linked_ctx.root.clone()),
                scroll: 0,
            },
        );
        state.worktrees.rows = vec![
            state::WorktreeRow {
                path: main_ctx.root.clone(),
                name: "repo".into(),
                is_main: true,
                is_current: true,
                ..Default::default()
            },
            state::WorktreeRow {
                path: linked_ctx.root.clone(),
                name: "linked".into(),
                branch: Some("linked".into()),
                is_current: false,
                ..Default::default()
            },
        ];
        let writer = ops::GitWriter::spawn();
        let tab_worker = ops::TabWorker::spawn();
        let (dialog_tx, _dialog_rx) = std::sync::mpsc::channel();
        let changed = perform_worktrees_action(
            &mut state,
            &writer,
            &dialog_tx,
            "session:s",
            &tab_worker,
            render::WorktreesAction::Switch,
            Instant::now(),
        );
        assert!(changed);
        assert_eq!(state.repo.root, linked_ctx.root);
        assert!(matches!(state.view, ViewState::Changes { .. }));
        assert!(state.back.is_empty());
    }

    #[test]
    fn commit_detail_window_actions_open_compare_and_back_to_commit() {
        let mut state = test_state();
        let mut commit = commit_with('c', "Compare me");
        commit.id = oid('c');
        commit.parents = vec![oid('b')];
        state.view = ViewState::Commit {
            id: oid('c'),
            selected_file: None,
            scroll: 0,
        };
        state.apply_commit_detail(
            CommitDetail {
                commit,
                files: vec![],
            },
            vec![],
            state.generation,
        );
        let (dialog_tx, _dialog_rx) = std::sync::mpsc::channel();
        assert!(perform_commit_git_action(
            &mut state,
            &dialog_tx,
            "session:s",
            render::CommitAction::CompareHead,
            Instant::now(),
        ));
        assert!(matches!(
            &state.view,
            ViewState::Compare {
                commit,
                target: CompareTarget::Head,
                selected: None,
                scroll: 0
            } if commit == &oid('c')
        ));
        assert!(state.compare.loading);
        assert!(state.compare.generation.is_none());

        // Simulate the loaded compare result.
        let rename = FileChange {
            path: RepoPath::new("new.txt").unwrap(),
            old_path: Some(RepoPath::new("old.txt").unwrap()),
            kind: ChangeKind::Renamed,
            additions: Some(2),
            deletions: Some(1),
            binary: false,
            submodule: false,
            submodule_commit_changed: false,
        };
        let pair = DiffPair {
            old: DiffSide::Rev(oid('c')),
            new: DiffSide::Rev(oid('d')),
        };
        state.compare.files = Some(vec![rename.clone()]);
        state.compare.pair = Some(pair.clone());
        state.compare.loading = false;
        state.compare.generation = Some(state.generation);
        state.resolve_compare_selection();
        let (got_pair, path, old_path) = state.compare_diff_target().unwrap();
        assert_eq!(got_pair, pair);
        assert_eq!(path, rename.path);
        assert_eq!(old_path, Some(RepoPath::new("old.txt").unwrap()));
        assert_eq!(state.compare_summary(), (1, 2, 1));

        let diff = current_diff_target(&state).expect("compare preview diff target");
        assert_eq!(diff.0.owner, DiffOwner::ComparePreview);
        assert_eq!(diff.0.pair, pair);
        assert_eq!(diff.0.old_path, Some(RepoPath::new("old.txt").unwrap()));

        assert!(perform_compare_action(
            &mut state,
            render::CompareAction::OpenDiff
        ));
        assert!(matches!(&state.view, ViewState::FileDiff { path: p, .. } if p == &rename.path));
        assert!(state.back());
        assert!(matches!(state.view, ViewState::Compare { .. }));
        assert!(state.back());
        assert!(matches!(
            &state.view,
            ViewState::Commit { id, .. } if id == &oid('c')
        ));
    }

    #[test]
    fn compare_actions_require_a_loaded_commit_detail() {
        let mut state = test_state();
        state.view = ViewState::Commit {
            id: oid('c'),
            selected_file: None,
            scroll: 0,
        };
        let (dialog_tx, _dialog_rx) = std::sync::mpsc::channel();
        assert!(!perform_commit_git_action(
            &mut state,
            &dialog_tx,
            "session:s",
            render::CommitAction::CompareTree,
            Instant::now(),
        ));
        assert!(matches!(state.view, ViewState::Commit { .. }));
    }

    #[test]
    fn action_helpers_refuse_while_an_operation_is_in_progress() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("repo");
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::write(root.join(".git/CHERRY_PICK_HEAD"), "deadbeef\n").unwrap();
        let repo = RepositoryContext {
            root: root.clone(),
            git_dir: root.join(".git"),
            head: Head::Branch("main".into()),
            upstream: None,
        };
        let mut state = GitWorkspaceState::with_view(
            repo,
            ViewState::Changes {
                filter: ChangesFilter::All,
                selected: None,
                scroll: 0,
            },
        );
        let now = Instant::now();
        assert!(refuse_in_progress_action(&mut state, now));
        let notice = state.op.last_result.as_ref().expect("refusal notice");
        assert!(!notice.ok);
        assert!(
            notice.message.contains("cherry-pick in progress"),
            "{notice:?}"
        );

        let (dialog_tx, _dialog_rx) = std::sync::mpsc::channel();
        state.op.last_result = None;
        assert!(perform_checkout_branch(
            &mut state,
            &dialog_tx,
            "session:s",
            "feature",
            now,
        ));
        assert!(!state.op.dialog_open, "refusal must not open a dialog");
        assert!(
            state
                .op
                .last_result
                .as_ref()
                .is_some_and(|notice| notice.message.contains("cherry-pick in progress")),
            "{:?}",
            state.op.last_result
        );

        std::fs::remove_file(root.join(".git/CHERRY_PICK_HEAD")).unwrap();
        std::fs::write(root.join(".git/BISECT_LOG"), "git bisect start\n").unwrap();
        state.op.last_result = None;
        assert!(perform_checkout_branch(
            &mut state,
            &dialog_tx,
            "session:s",
            "feature",
            now,
        ));
        assert!(!state.op.dialog_open, "bisect refusal opens no dialog");
        let notice = state.op.last_result.as_ref().expect("bisect notice");
        assert!(notice.message.contains("bisect in progress"), "{notice:?}");
        assert!(notice.message.contains("git bisect reset"), "{notice:?}");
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

    fn conflict_state(root: &Path) -> GitWorkspaceState {
        let repo = discover(root).unwrap();
        let mut state = GitWorkspaceState::with_view(
            repo,
            ViewState::Changes {
                filter: ChangesFilter::All,
                selected: Some((Side::Unstaged, RepoPath::new("a.txt").unwrap())),
                scroll: 0,
            },
        );
        state.changes.status = Some(rex_explorer_core::git::status::status(&state.repo).unwrap());
        state.changes.conflicts = conflict::conflict_entries(&state.repo).unwrap();
        state
    }

    #[test]
    fn conflict_action_aborts_when_cached_kind_changed_and_uses_fresh_labels() {
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("repo");
        std::fs::create_dir_all(&root).unwrap();
        git_ok(&root, &["init", "-q", "-b", "main"]);
        std::fs::write(root.join("a.txt"), "base\n").unwrap();
        git_ok(&root, &["add", "a.txt"]);
        git_ok(&root, &["commit", "-q", "-m", "base"]);
        git_ok(&root, &["checkout", "-q", "-b", "feature"]);
        std::fs::write(root.join("a.txt"), "feature\n").unwrap();
        git_ok(&root, &["commit", "-q", "-am", "feature"]);
        git_ok(&root, &["checkout", "-q", "main"]);
        std::fs::write(root.join("a.txt"), "main\n").unwrap();
        git_ok(&root, &["commit", "-q", "-am", "main"]);
        let out = std::process::Command::new("git")
            .current_dir(&root)
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "merge",
                "feature",
            ])
            .output()
            .unwrap();
        assert!(!out.status.success());

        let mut state = conflict_state(&root);
        let fresh_kind = state.changes.conflicts[0].kind;
        let labels = conflict::side_labels(
            &state.repo,
            detect_in_progress(&state.repo).map(|operation| operation.kind),
        );
        assert_eq!(labels.ours, "main");
        assert_eq!(labels.theirs, "feature");
        let action = conflict_write_kind_for_intent(
            &ConflictIntent::Side(conflict::Side::Ours),
            fresh_kind,
            &labels,
        )
        .unwrap();
        assert_eq!(
            action,
            conflict_action::ConflictWriteKind::TakeSide {
                side: conflict::Side::Ours,
                side_label: "main".to_string(),
            }
        );

        // Render cached a different kind and stale labels.
        state.changes.conflicts[0].kind = conflict::ConflictKind::DeletedByThem;
        state.changes.side_labels = conflict::SideLabels {
            ours: "stale-ours".to_string(),
            theirs: "stale-theirs".to_string(),
        };
        let old_generation = state.generation;
        let writer = ops::GitWriter::spawn();
        let (dialog_tx, dialog_rx) = std::sync::mpsc::channel();
        let now = Instant::now();
        assert!(start_conflict_write(
            &mut state,
            &writer,
            &dialog_tx,
            "session:s",
            ConflictIntent::Side(conflict::Side::Ours),
            now,
        ));
        let notice = state.op.last_result.as_ref().expect("notice");
        assert!(!notice.ok);
        assert_eq!(notice.message, "conflict changed — review again");
        assert!(state.generation > old_generation, "must refresh");
        assert!(writer.try_recv().is_none(), "must not submit a write");
        assert!(dialog_rx.try_recv().is_err(), "must not open a dialog");
        assert!(!state.op.dialog_open && !state.op.running);
        assert!(!conflict::conflict_entries(&state.repo).unwrap().is_empty());
    }

    #[test]
    fn keep_file_action_refuses_missing_file_with_notice() {
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("repo");
        std::fs::create_dir_all(&root).unwrap();
        git_ok(&root, &["init", "-q", "-b", "main"]);
        std::fs::write(root.join("a.txt"), "base\n").unwrap();
        git_ok(&root, &["add", "a.txt"]);
        git_ok(&root, &["commit", "-q", "-m", "base"]);
        git_ok(&root, &["checkout", "-q", "-b", "feature"]);
        git_ok(&root, &["rm", "-q", "a.txt"]);
        git_ok(&root, &["commit", "-q", "-m", "delete"]);
        git_ok(&root, &["checkout", "-q", "main"]);
        std::fs::write(root.join("a.txt"), "main\n").unwrap();
        git_ok(&root, &["commit", "-q", "-am", "main"]);
        let out = std::process::Command::new("git")
            .current_dir(&root)
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "merge",
                "feature",
            ])
            .output()
            .unwrap();
        assert!(!out.status.success());
        std::fs::remove_file(root.join("a.txt")).unwrap();

        let mut state = conflict_state(&root);
        let writer = ops::GitWriter::spawn();
        let (dialog_tx, dialog_rx) = std::sync::mpsc::channel();
        let now = Instant::now();
        assert!(start_conflict_write(
            &mut state,
            &writer,
            &dialog_tx,
            "session:s",
            ConflictIntent::Action(render::ChangesAction::KeepFile),
            now,
        ));
        let notice = state.op.last_result.as_ref().expect("notice");
        assert!(!notice.ok);
        assert_eq!(notice.message, "file is missing — use Delete file");
        assert!(writer.try_recv().is_none());
        assert!(dialog_rx.try_recv().is_err());
    }

    #[test]
    fn banner_continue_is_refused_while_conflicts_remain() {
        let mut state = test_state();
        state.in_progress = state::InProgressState {
            kind: Some(rex_explorer_core::git::in_progress::InProgressKind::CherryPick),
            conflicts: Some(2),
            empty: false,
            generation: Some(1),
            loading: false,
        };
        let (dialog_tx, _dialog_rx) = std::sync::mpsc::channel();
        let writer = ops::GitWriter::spawn();
        let now = Instant::now();
        assert!(perform_banner_action(
            &mut state,
            &writer,
            &dialog_tx,
            "session:s",
            render::BannerAction::Continue,
            now,
        ));
        assert!(!state.op.dialog_open, "disabled Continue opens no dialog");
        let notice = state.op.last_result.as_ref().expect("refusal notice");
        assert!(
            notice.message.contains("resolve 2 conflicted files"),
            "{notice:?}"
        );
    }

    #[test]
    fn banner_skip_submits_write_without_dialog() {
        let mut state = test_state();
        state.in_progress = state::InProgressState {
            kind: Some(rex_explorer_core::git::in_progress::InProgressKind::CherryPick),
            conflicts: Some(0),
            empty: true,
            generation: Some(1),
            loading: false,
        };
        let (dialog_tx, _dialog_rx) = std::sync::mpsc::channel();
        let writer = ops::GitWriter::spawn();
        let now = Instant::now();
        assert!(perform_banner_action(
            &mut state,
            &writer,
            &dialog_tx,
            "session:s",
            render::BannerAction::Skip,
            now,
        ));
        assert!(!state.op.dialog_open, "Skip does not open a dialog");
        assert!(state.op.running, "Skip submits a write immediately");
    }

    #[test]
    fn checkout_branch_navigation_sets_pending_checkout_and_clears_on_other_targets() {
        let mut state = test_state();
        let mut stamp = None;
        let nav = socket::NavigateRequest {
            repo: state.repo.clone(),
            target: socket::NavigateTarget::CheckoutBranch {
                branch: "feature".into(),
                oid: Some(oid('a')),
            },
        };
        apply_navigate(&mut state, nav, &mut stamp);
        assert_eq!(state.pending_checkout.as_deref(), Some("feature"));
        assert!(matches!(
            &state.view,
            ViewState::Commit { id, .. } if id == &oid('a')
        ));
        let other = socket::NavigateRequest {
            repo: state.repo.clone(),
            target: socket::NavigateTarget::Graph { selected: None },
        };
        apply_navigate(&mut state, other, &mut stamp);
        assert!(state.pending_checkout.is_none());
    }

    #[test]
    fn sync_actions_refuse_detached_head_and_in_progress_operations() {
        let writer = ops::GitWriter::spawn();
        let (dialog_tx, _dialog_rx) = std::sync::mpsc::channel();
        let now = Instant::now();
        let mut state = test_state();
        state.repo.head = Head::Detached(oid('a'));
        for action in [render::SyncAction::Pull, render::SyncAction::Push] {
            assert!(perform_sync_action(
                &mut state,
                &writer,
                &dialog_tx,
                "session:s",
                action,
                now
            ));
            let notice = state.op.last_result.as_ref().expect("notice");
            assert!(!notice.ok, "{action:?}");
            assert!(notice.message.contains("detached HEAD"), "{notice:?}");
            assert!(!state.op.running);
        }

        let tmp = tempfile::tempdir().unwrap();
        let git_dir = tmp.path().join(".git");
        std::fs::create_dir_all(&git_dir).unwrap();
        std::fs::write(git_dir.join("MERGE_HEAD"), format!("{}\n", oid('a'))).unwrap();
        let repo = RepositoryContext {
            root: tmp.path().to_path_buf(),
            git_dir,
            head: Head::Branch("main".into()),
            upstream: None,
        };
        let mut state = GitWorkspaceState::with_view(
            repo,
            ViewState::Changes {
                filter: ChangesFilter::All,
                selected: None,
                scroll: 0,
            },
        );
        for action in [render::SyncAction::Pull, render::SyncAction::Push] {
            assert!(perform_sync_action(
                &mut state,
                &writer,
                &dialog_tx,
                "session:s",
                action,
                now
            ));
            let notice = state.op.last_result.as_ref().expect("notice");
            assert!(!notice.ok, "{action:?}");
            assert!(
                notice.message.contains("merge in progress"),
                "{action:?}: {notice:?}"
            );
            assert!(!state.op.running, "{action:?} must not start a write");
        }
    }

    #[test]
    fn sync_navigation_keeps_the_current_view_and_switches_repo() {
        let mut state = test_state();
        state.view = ViewState::Graph {
            selected: Some(oid('a')),
            top: 3,
        };
        let mut stamp = None;
        let same_repo = socket::NavigateRequest {
            repo: state.repo.clone(),
            target: socket::NavigateTarget::Sync {
                action: render::SyncAction::Fetch,
            },
        };
        assert!(apply_navigate(&mut state, same_repo, &mut stamp).is_none());
        assert!(matches!(
            state.view,
            ViewState::Graph {
                selected: Some(_),
                top: 3
            }
        ));

        let other_repo = RepositoryContext {
            root: PathBuf::from("/tmp/other-repo"),
            git_dir: PathBuf::from("/tmp/other-repo/.git"),
            head: Head::Branch("main".into()),
            upstream: None,
        };
        let other = socket::NavigateRequest {
            repo: other_repo.clone(),
            target: socket::NavigateTarget::Sync {
                action: render::SyncAction::Push,
            },
        };
        assert!(apply_navigate(&mut state, other, &mut stamp).is_none());
        assert_eq!(state.repo.root, other_repo.root);
        assert!(matches!(state.view, ViewState::Changes { .. }));
    }

    #[test]
    fn file_diff_patch_key_stages_selected_hunk_and_keeps_cursor_on_hunk() {
        if !std::process::Command::new("git")
            .arg("--version")
            .output()
            .map(|out| out.status.success())
            .unwrap_or(false)
        {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("repo");
        std::fs::create_dir_all(&root).unwrap();
        let git = |args: &[&str]| {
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
                .args(args)
                .output()
                .expect("git spawns");
            assert!(
                out.status.success(),
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8_lossy(&out.stdout).into_owned()
        };
        git(&["init", "-q", "-b", "main"]);
        std::fs::write(root.join("f.txt"), "a\nb\nc\n").unwrap();
        git(&["add", "f.txt"]);
        git(&["commit", "-q", "-m", "init"]);
        std::fs::write(root.join("f.txt"), "a\nB\nc\n").unwrap();
        let ctx = discover(&root).unwrap();
        let path = RepoPath::new("f.txt").unwrap();
        let loaded =
            crate::diff::load_patch_diff(&root, PatchSource::Unstaged, &path, None).unwrap();
        let file = loaded.file.expect("file diff");
        let patch = loaded.patch.expect("patch");
        let mut state = GitWorkspaceState::with_view(
            ctx.clone(),
            ViewState::FileDiff {
                pair: DiffPair {
                    old: rex_explorer_core::git::diff::DiffSide::Index,
                    new: rex_explorer_core::git::diff::DiffSide::WorkTree,
                },
                path,
                scroll: 0,
            },
        );
        state.file_diff.file = Some(file);
        state.file_diff.patch = Some(patch);
        let writer = ops::GitWriter::spawn();
        let (dialog_tx, _dialog_rx) = std::sync::mpsc::channel();
        let handled = perform_file_diff_patch_key(
            &mut state,
            &writer,
            &dialog_tx,
            "session:s",
            render::ChangesAction::Stage,
            Instant::now(),
        );
        assert_eq!(handled, Some(true));
        assert!(state.op.running);
        let patch = state.file_diff.patch.as_ref().unwrap();
        assert_eq!(patch.keep_hunk, Some(0));
        assert!(patch.selected.is_empty());
        let completion = writer.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(completion.result.is_ok(), "{completion:?}");
        assert_eq!(git(&["show", ":f.txt"]), "a\nB\nc\n");
    }

    #[test]
    fn changes_preview_hunk_click_stages_the_hunk() {
        if !std::process::Command::new("git")
            .arg("--version")
            .output()
            .map(|out| out.status.success())
            .unwrap_or(false)
        {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("repo");
        std::fs::create_dir_all(&root).unwrap();
        let git = |args: &[&str]| {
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
                .args(args)
                .output()
                .expect("git spawns");
            assert!(
                out.status.success(),
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8_lossy(&out.stdout).into_owned()
        };
        git(&["init", "-q", "-b", "main"]);
        std::fs::write(root.join("f.txt"), "a\nb\nc\n").unwrap();
        git(&["add", "f.txt"]);
        git(&["commit", "-q", "-m", "init"]);
        std::fs::write(root.join("f.txt"), "a\nB\nc\n").unwrap();
        let ctx = discover(&root).unwrap();
        let path = RepoPath::new("f.txt").unwrap();
        let loaded =
            crate::diff::load_patch_diff(&root, PatchSource::Unstaged, &path, None).unwrap();
        let mut state = GitWorkspaceState::with_view(
            ctx,
            ViewState::Changes {
                filter: ChangesFilter::All,
                selected: Some((Side::Unstaged, path.clone())),
                scroll: 0,
            },
        );
        state.changes.status = Some(rex_explorer_core::git::status::GitStatus {
            staged: vec![],
            unstaged: vec![rex_explorer_core::git::status::FileChange {
                path,
                old_path: None,
                kind: rex_explorer_core::git::status::ChangeKind::Modified,
                additions: Some(1),
                deletions: Some(1),
                binary: false,
                submodule: false,
                submodule_commit_changed: false,
            }],
            untracked: vec![],
            conflicted: vec![],
        });
        state.changes.preview.file = loaded.file;
        state.changes.preview.patch = loaded.patch;
        state.changes.preview.side = Some(state::ChangesSide::Unstaged);
        state.changes.preview.path = Some(RepoPath::new("f.txt").unwrap());
        let writer = ops::GitWriter::spawn();
        let (dialog_tx, _dialog_rx) = std::sync::mpsc::channel();
        let redraw = perform_hunk_click(
            &mut state,
            &writer,
            &dialog_tx,
            "session:s",
            PatchOwner::ChangesPreview,
            render::HunkClick {
                hunk: 0,
                link: render::HunkLink::Stage,
            },
            Instant::now(),
        );
        assert!(redraw);
        let completion = writer.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(completion.result.is_ok(), "{completion:?}");
        assert_eq!(git(&["show", ":f.txt"]), "a\nB\nc\n");
    }

    #[cfg(unix)]
    #[test]
    fn file_diff_mode_action_stages_only_mode() {
        use std::os::unix::fs::PermissionsExt;
        if !std::process::Command::new("git")
            .arg("--version")
            .output()
            .map(|out| out.status.success())
            .unwrap_or(false)
        {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("repo");
        std::fs::create_dir_all(&root).unwrap();
        let git = |args: &[&str]| {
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
                .args(args)
                .output()
                .expect("git spawns");
            assert!(
                out.status.success(),
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8_lossy(&out.stdout).into_owned()
        };
        git(&["init", "-q", "-b", "main"]);
        std::fs::write(root.join("f.txt"), "a\nb\nc\n").unwrap();
        git(&["add", "f.txt"]);
        git(&["commit", "-q", "-m", "init"]);
        std::fs::write(root.join("f.txt"), "a\nB\nc\n").unwrap();
        std::fs::set_permissions(root.join("f.txt"), std::fs::Permissions::from_mode(0o755))
            .unwrap();
        let ctx = discover(&root).unwrap();
        let path = RepoPath::new("f.txt").unwrap();
        let loaded =
            crate::diff::load_patch_diff(&root, PatchSource::Unstaged, &path, None).unwrap();
        let mut state = GitWorkspaceState::with_view(
            ctx,
            ViewState::FileDiff {
                pair: DiffPair {
                    old: rex_explorer_core::git::diff::DiffSide::Index,
                    new: rex_explorer_core::git::diff::DiffSide::WorkTree,
                },
                path: path.clone(),
                scroll: 0,
            },
        );
        state.file_diff.path = Some(path);
        state.file_diff.file = loaded.file;
        state.file_diff.patch = loaded.patch;
        let writer = ops::GitWriter::spawn();
        let (dialog_tx, _dialog_rx) = std::sync::mpsc::channel();
        let handled = perform_action(
            &mut state,
            &writer,
            &dialog_tx,
            "session:s",
            render::ChangesAction::StageMode,
            Instant::now(),
        );
        assert!(handled);
        let completion = writer.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(completion.result.is_ok(), "{completion:?}");
        assert_eq!(git(&["show", ":f.txt"]), "a\nb\nc\n");
        let stage = git(&["ls-files", "--stage", "--", "f.txt"]);
        assert!(stage.starts_with("100755 "), "{stage}");
        assert_ne!(
            std::fs::metadata(root.join("f.txt"))
                .unwrap()
                .permissions()
                .mode()
                & 0o111,
            0
        );
    }

    #[test]
    fn changes_enter_on_submodule_opens_it_as_workspace_repo() {
        use rex_explorer_core::git::submodule::SubmoduleEntry;
        let available = std::process::Command::new("git")
            .arg("--version")
            .output()
            .map(|out| out.status.success())
            .unwrap_or(false);
        if !available {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("repo");
        let sub = root.join("libs/foo");
        for (dir, file) in [(&root, "root.txt"), (&sub, "sub.txt")] {
            std::fs::create_dir_all(dir).unwrap();
            let git = |args: &[&str]| {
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
                assert!(out.status.success(), "git {args:?}: {out:?}");
            };
            git(&["init", "-q", "-b", "main"]);
            std::fs::write(dir.join(file), "x\n").unwrap();
            git(&["add", file]);
            git(&["commit", "-q", "-m", "init"]);
        }
        let root_ctx = discover(&root).unwrap();
        let sub_ctx = discover(&sub).unwrap();
        let recorded = Oid::new(&"c".repeat(40)).unwrap();
        let checked = Oid::new(&"d".repeat(40)).unwrap();
        let mut state = GitWorkspaceState::with_view(
            root_ctx.clone(),
            ViewState::Changes {
                filter: ChangesFilter::All,
                selected: Some((Side::Unstaged, RepoPath::new("libs/foo").unwrap())),
                scroll: 0,
            },
        );
        state.changes.status = Some(GitStatus {
            staged: vec![],
            unstaged: vec![FileChange {
                path: RepoPath::new("libs/foo").unwrap(),
                old_path: None,
                kind: ChangeKind::Modified,
                additions: None,
                deletions: None,
                binary: false,
                submodule: true,
                submodule_commit_changed: true,
            }],
            untracked: vec![],
            conflicted: vec![],
        });
        state.changes.submodules = vec![SubmoduleEntry {
            path: "libs/foo".into(),
            name: "libs/foo".into(),
            url: None,
            recorded,
            checked_out: Some(checked),
            state: rex_explorer_core::git::submodule::SubmoduleState::Moved,
            dirty: false,
            not_checked: false,
            depth: 1,
        }];
        assert!(state.selected_change().unwrap().submodule);
        assert!(
            current_diff_target(&state).is_none(),
            "submodule rows do not load a text diff"
        );
        let writer = ops::GitWriter::spawn();
        let (dialog_tx, _dialog_rx) = std::sync::mpsc::channel();
        let handled = perform_action(
            &mut state,
            &writer,
            &dialog_tx,
            "session:s",
            render::ChangesAction::OpenDiff,
            Instant::now(),
        );
        assert!(handled);
        assert_eq!(state.repo.root, sub_ctx.root);
        assert!(
            matches!(state.view, ViewState::Changes { .. }),
            "submodule opens on Changes: {:?}",
            state.view
        );

        // An uninitialized submodule cannot be discovered: keep the repo and
        // show the init hint instead.
        let mut uninitialized = GitWorkspaceState::new(root_ctx.clone());
        assert!(open_submodule_workspace(
            &mut uninitialized,
            &RepoPath::new("libs/missing").unwrap(),
            Instant::now(),
        ));
        assert!(same_repo_path(&uninitialized.repo.root, &root));
        assert!(
            uninitialized
                .op
                .last_result
                .as_ref()
                .is_some_and(|notice| notice.message.contains("git submodule update --init")),
            "{:?}",
            uninitialized.op.last_result
        );

        // An empty submodule directory still discovers the superproject as its
        // repo root; it must be rejected as uninitialized instead of re-rooting.
        let empty_dir = root.join("libs/empty");
        std::fs::create_dir_all(&empty_dir).unwrap();
        let mut empty = GitWorkspaceState::new(root_ctx);
        assert!(open_submodule_workspace(
            &mut empty,
            &RepoPath::new("libs/empty").unwrap(),
            Instant::now(),
        ));
        assert!(same_repo_path(&empty.repo.root, &root));
        assert!(
            empty
                .op
                .last_result
                .as_ref()
                .is_some_and(|notice| notice.message.contains("git submodule update --init")),
            "{:?}",
            empty.op.last_result
        );
    }
}

#[cfg(test)]
mod branch_compare_mod_tests {
    use super::*;
    use rex_explorer_core::git::compare::BranchCompare;
    use rex_explorer_core::git::repo::RepositoryContext;
    use rex_explorer_core::git::status::{ChangeKind, FileChange};
    use std::path::PathBuf;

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

    fn state() -> GitWorkspaceState {
        GitWorkspaceState::with_view(
            repo(),
            ViewState::Changes {
                filter: ChangesFilter::All,
                selected: None,
                scroll: 0,
            },
        )
    }

    #[test]
    fn open_swap_tab_and_actions_push_and_back_restores() {
        let mut state = state();
        assert!(open_branch_compare(
            &mut state,
            "main".into(),
            "feature".into()
        ));
        assert!(matches!(
            &state.view,
            ViewState::BranchCompare { base, target, tab: state::CompareTab::MergeBase, .. }
                if base == "main" && target == "feature"
        ));
        assert!(state.branch_compare.loading);
        assert!(state.branch_compare.base.as_deref() == Some("main"));

        assert!(swap_branch_compare(&mut state));
        assert!(matches!(
            &state.view,
            ViewState::BranchCompare { base, target, .. }
                if base == "feature" && target == "main"
        ));

        state.branch_compare = state::BranchCompareState {
            base: Some("feature".into()),
            target: Some("main".into()),
            data: Some(BranchCompare {
                base: oid('a'),
                target: oid('b'),
                base_label: "feature".into(),
                target_label: "main".into(),
                ahead: 1,
                behind: 0,
                merge_base: Some(oid('c')),
                merge_base_changes: Some(vec![FileChange {
                    path: RepoPath::new("main.txt").unwrap(),
                    old_path: None,
                    kind: ChangeKind::Added,
                    additions: Some(1),
                    deletions: Some(0),
                    binary: false,
                    submodule: false,
                    submodule_commit_changed: false,
                }]),
                direct_changes: vec![],
                target_only: vec![],
                base_only: vec![],
                target_only_has_more: false,
                base_only_has_more: false,
            }),
            generation: Some(state.generation),
            page: 1,
            ..Default::default()
        };
        state.resolve_branch_compare_selection();
        assert!(set_branch_compare_tab(
            &mut state,
            state::CompareTab::Direct
        ));
        assert!(matches!(
            &state.view,
            ViewState::BranchCompare {
                tab: state::CompareTab::Direct,
                ..
            }
        ));
        assert!(set_branch_compare_tab(
            &mut state,
            state::CompareTab::MergeBase
        ));
        assert!(perform_branch_compare_action(
            &mut state,
            render::BranchCompareAction::OpenDiff
        ));
        assert!(matches!(&state.view, ViewState::FileDiff { .. }));
        assert!(state.back());
        assert!(matches!(&state.view, ViewState::BranchCompare { .. }));
        assert!(state.back());
        assert!(matches!(&state.view, ViewState::Changes { .. }));
    }

    #[test]
    fn compare_branches_dialog_outcome_pushes_view() {
        let mut state = state();
        let writer = ops::GitWriter::spawn();
        ops::finish_dialog(
            &mut state,
            ops::DialogOutcome::CompareBranches {
                branch: "feature".into(),
            },
            &writer,
            Instant::now(),
        );
        assert!(matches!(
            &state.view,
            ViewState::BranchCompare { base, target, .. }
                if base == "feature" && target == "HEAD"
        ));
        assert!(state.branch_compare.loading);
    }
}

#[cfg(test)]
mod blame_mod_tests {
    use super::*;
    use rex_explorer_core::git::blame::{Blame, BlameLine, BlamePrevious};
    use rex_explorer_core::git::repo::RepositoryContext;
    use std::path::PathBuf;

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

    fn state_with_blame() -> GitWorkspaceState {
        let previous = BlamePrevious {
            commit: oid('b'),
            path: RepoPath::new("old.rs").unwrap(),
        };
        let mut state = GitWorkspaceState::with_view(
            repo(),
            ViewState::Blame {
                path: RepoPath::new("a.rs").unwrap(),
                rev: Some(oid('c')),
                selected_line: Some(1),
                scroll: 0,
            },
        );
        state.blame = state::BlameState {
            path: Some(RepoPath::new("a.rs").unwrap()),
            rev: Some(oid('c')),
            data: Some(Blame {
                path: RepoPath::new("a.rs").unwrap(),
                rev: Some(oid('c')),
                lines: vec![
                    BlameLine {
                        commit: oid('c'),
                        original_line: 1,
                        final_line: 1,
                        author: "Ada".into(),
                        author_time: 0,
                        summary: "s".into(),
                        path: RepoPath::new("a.rs").unwrap(),
                        previous: Some(previous),
                        uncommitted: false,
                        content: "line".into(),
                    },
                    BlameLine {
                        commit: oid('0'),
                        original_line: 2,
                        final_line: 2,
                        author: "Not Committed Yet".into(),
                        author_time: 0,
                        summary: "s".into(),
                        path: RepoPath::new("a.rs").unwrap(),
                        previous: None,
                        uncommitted: true,
                        content: "new".into(),
                    },
                ],
            }),
            loading: false,
            error: None,
            generation: Some(0),
        };
        state
    }

    #[test]
    fn blame_actions_push_diff_parent_blame_and_commit() {
        let mut state = state_with_blame();
        assert!(perform_blame_action(
            &mut state,
            render::BlameAction::OpenDiff
        ));
        assert!(matches!(
            &state.view,
            ViewState::FileDiff { pair, path, .. }
                if pair.old == DiffSide::Rev(oid('b'))
                    && pair.new == DiffSide::Rev(oid('c'))
                    && path == &RepoPath::new("a.rs").unwrap()
        ));
        assert!(state.back());
        assert!(perform_blame_action(
            &mut state,
            render::BlameAction::OpenCommit
        ));
        assert!(matches!(&state.view, ViewState::Commit { id, .. } if id == &oid('c')));
        assert!(state.back());
        assert!(perform_blame_action(
            &mut state,
            render::BlameAction::BlameParent
        ));
        assert!(matches!(
            &state.view,
            ViewState::Blame { path, rev: Some(rev), .. }
                if path == &RepoPath::new("old.rs").unwrap() && rev == &oid('b')
        ));
        assert!(state.blame.loading);
    }

    #[test]
    fn uncommitted_blame_line_opens_worktree_diff() {
        let mut state = state_with_blame();
        if let ViewState::Blame { selected_line, .. } = &mut state.view {
            *selected_line = Some(2);
        }
        assert!(perform_blame_action(
            &mut state,
            render::BlameAction::OpenDiff
        ));
        assert!(matches!(
            &state.view,
            ViewState::FileDiff { pair, .. }
                if pair.old == DiffSide::Empty && pair.new == DiffSide::WorkTree
        ));
        assert!(!perform_blame_action(
            &mut state,
            render::BlameAction::OpenCommit
        ));
    }

    #[test]
    fn navigation_back_across_history_blame_and_compare_restores_each_view() {
        let mut state = GitWorkspaceState::with_view(
            repo(),
            ViewState::Changes {
                filter: ChangesFilter::All,
                selected: None,
                scroll: 0,
            },
        );
        state.push_view(ViewState::History {
            path: RepoPath::new("a.rs").unwrap(),
            selected: None,
            scroll: 2,
        });
        state.push_view(ViewState::Blame {
            path: RepoPath::new("a.rs").unwrap(),
            rev: None,
            selected_line: Some(2),
            scroll: 1,
        });
        state.push_view(ViewState::BranchCompare {
            base: "main".into(),
            target: "feature".into(),
            tab: state::CompareTab::Direct,
            selected_file: None,
            selected_commit: None,
            scroll: 3,
        });
        assert!(state.back());
        assert!(matches!(
            &state.view,
            ViewState::Blame {
                selected_line: Some(2),
                scroll: 1,
                ..
            }
        ));
        assert!(state.back());
        assert!(matches!(&state.view, ViewState::History { scroll: 2, .. }));
        assert!(state.back());
        assert!(matches!(&state.view, ViewState::Changes { .. }));
    }
}

#[cfg(test)]
mod agent_workspace_tests {
    use super::*;
    use crate::git_workspace::state::CommitAgentLink;

    fn repo_ctx() -> RepositoryContext {
        RepositoryContext {
            root: PathBuf::from("/tmp/myrepo"),
            git_dir: PathBuf::from("/tmp/myrepo/.git"),
            head: Head::Branch("main".to_string()),
            upstream: None,
        }
    }

    #[test]
    fn session_changes_navigate_target_maps_to_the_view() {
        let view = view_for_target(&socket::NavigateTarget::SessionChanges {
            block_id: "block:01a2".to_string(),
        });
        match view {
            ViewState::SessionChanges { session_id, .. } => assert!(session_id.is_empty()),
            other => panic!("unexpected view: {other:?}"),
        }
    }

    #[test]
    fn agent_link_opens_session_changes_and_back_returns() {
        let mut state = GitWorkspaceState::new(repo_ctx());
        let link = CommitAgentLink {
            block_id: Some("block:01a2a309-981d-768f".to_string()),
            agent: "claude".to_string(),
            session_id: "session-01a2a309".to_string(),
            live: true,
            status: Some("working".to_string()),
            worktree_path: PathBuf::from("/tmp/myrepo"),
        };
        assert!(open_session_changes_from_link(&mut state, &link));
        assert!(matches!(
            &state.view,
            ViewState::SessionChanges { session_id, agent, live, .. }
                if session_id == "session-01a2a309" && agent == "claude" && *live
        ));
        assert_eq!(state.back.len(), 1);
        assert!(state.pending_session_block.is_some());
        assert!(perform_session_action(
            &mut state,
            render::SessionAction::Back
        ));
        assert!(matches!(state.view, ViewState::Changes { .. }));
        assert_eq!(state.pending_session_block, None);
    }
}

#[cfg(test)]
mod reflog_workspace_tests {
    use super::*;
    use rex_explorer_core::git::reflog::{ReflogAction as ChipAction, ReflogEntry, ReflogHead};
    use rex_explorer_core::git::repo::{Head, Oid, RepositoryContext};
    use std::path::PathBuf;

    fn repo() -> RepositoryContext {
        RepositoryContext {
            root: PathBuf::from("/tmp/myrepo"),
            git_dir: PathBuf::from("/tmp/myrepo/.git"),
            head: Head::Branch("main".to_string()),
            upstream: None,
        }
    }

    fn entry(sha: char, exists: bool) -> ReflogEntry {
        ReflogEntry {
            sha: Oid::new(&sha.to_string().repeat(40)).unwrap(),
            selector: "HEAD@{0}".to_string(),
            action: ChipAction::Reset,
            message: "reset: moving to HEAD~1".to_string(),
            subject: "lost work".to_string(),
            committed_at: 1_704_067_200,
            reflog_at: 1_704_067_200,
            reflog_tz: "+0000".to_string(),
            exists,
            present: exists,
        }
    }

    fn head(entry: &ReflogEntry) -> ReflogHead {
        ReflogHead::from_entry(entry)
    }

    fn page(entries: Vec<ReflogEntry>, has_more: bool, newest: Option<ReflogHead>) -> ReflogPage {
        ReflogPage {
            entries,
            has_more,
            reason: None,
            note: None,
            newest,
        }
    }

    fn reflog_state(selected: Option<usize>, entries: Vec<ReflogEntry>) -> GitWorkspaceState {
        let mut state = GitWorkspaceState::with_view(
            repo(),
            ViewState::Reflog {
                ref_name: "HEAD".to_string(),
                selected,
                scroll: 0,
            },
        );
        state.reflog = state::ReflogState {
            ref_name: Some("HEAD".to_string()),
            entries,
            generation: Some(0),
            ..Default::default()
        };
        state
    }

    #[test]
    fn reflog_view_routing_and_entry_point_helpers() {
        let view = view_for_target(&socket::NavigateTarget::Reflog {
            ref_name: "HEAD".to_string(),
        });
        assert_eq!(
            view,
            ViewState::Reflog {
                ref_name: "HEAD".to_string(),
                selected: None,
                scroll: 0
            }
        );
        let initial =
            initial_view(OpenView::Reflog, None, None, OpenSide::Unstaged, None, None).unwrap();
        assert!(matches!(
            initial,
            ViewState::Reflog { ref_name, selected: None, scroll: 0 } if ref_name == "HEAD"
        ));

        let mut state = GitWorkspaceState::with_view(
            repo(),
            ViewState::Graph {
                selected: None,
                top: 0,
            },
        );
        assert!(open_reflog_view(&mut state));
        assert!(matches!(
            &state.view,
            ViewState::Reflog { ref_name, selected: None, scroll: 0 } if ref_name == "HEAD"
        ));
        assert!(state.back(), "Reflog opens as a pushed view");
        assert!(matches!(state.view, ViewState::Graph { .. }));
    }

    #[test]
    fn reflog_actions_reuse_existing_flows_with_row_targets() {
        let live = entry('a', true);
        let state = reflog_state(Some(0), vec![live.clone()]);

        match reflog_action_job(&state, &live, render::ReflogAction::CreateBranch) {
            Some(ops::DialogJob::CreateBranch { source, .. }) => {
                assert_eq!(source, BranchSource::Commit(live.sha.clone()));
            }
            other => panic!("expected CreateBranch dialog job, got {other:?}"),
        }
        match reflog_action_job(&state, &live, render::ReflogAction::Reset) {
            Some(ops::DialogJob::Reset { oid, subject, .. }) => {
                assert_eq!(oid, live.sha);
                assert_eq!(subject, "lost work");
            }
            other => panic!("expected Reset dialog job, got {other:?}"),
        }
        match reflog_action_job(&state, &live, render::ReflogAction::Checkout) {
            Some(ops::DialogJob::CheckoutDetached { oid, subject, .. }) => {
                assert_eq!(oid, live.sha);
                assert_eq!(subject, "lost work");
            }
            other => panic!("expected CheckoutDetached dialog job, got {other:?}"),
        }
        assert!(reflog_action_job(&state, &live, render::ReflogAction::OpenCommit).is_none());
        assert!(reflog_action_job(&state, &live, render::ReflogAction::CopySha).is_none());
    }

    #[test]
    fn reflog_open_commit_pushes_commit_detail_and_gone_rows_only_copy() {
        let live = entry('a', true);
        let gone = entry('b', false);
        let mut state = reflog_state(Some(0), vec![live.clone(), gone.clone()]);
        let copied = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let copied_for_worker = Arc::clone(&copied);
        let clipboard = ops::ClipboardWorker::spawn_with(move |sha| {
            copied_for_worker.lock().unwrap().push(sha.to_string());
            true
        });
        let (dialog_tx, _dialog_rx) = std::sync::mpsc::channel();
        let now = Instant::now();

        assert!(perform_reflog_action(
            &mut state,
            &dialog_tx,
            "session:s",
            &clipboard,
            render::ReflogAction::OpenCommit,
            now,
        ));
        assert!(matches!(
            &state.view,
            ViewState::Commit { id, selected_file: None, scroll: 0 } if id == &live.sha
        ));
        assert!(state.commit.loading);

        // Gone row: every write/open action is refused, only Copy SHA runs.
        state.view = ViewState::Reflog {
            ref_name: "HEAD".to_string(),
            selected: Some(1),
            scroll: 0,
        };
        for action in [
            render::ReflogAction::OpenCommit,
            render::ReflogAction::CreateBranch,
            render::ReflogAction::Checkout,
            render::ReflogAction::Reset,
        ] {
            assert!(
                !perform_reflog_action(
                    &mut state,
                    &dialog_tx,
                    "session:s",
                    &clipboard,
                    action,
                    now,
                ),
                "{action:?} must be refused for a missing object"
            );
            assert!(!state.op.dialog_open, "{action:?} must not open a dialog");
        }
        assert!(!perform_reflog_action(
            &mut state,
            &dialog_tx,
            "session:s",
            &clipboard,
            render::ReflogAction::CopySha,
            now,
        ));
        let mut notified = false;
        for _ in 0..200 {
            if clipboard.try_recv().is_some() {
                notified = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(notified, "copy SHA should notify");
        assert_eq!(
            copied.lock().unwrap().first().map(String::as_str),
            Some(gone.sha.as_str())
        );
        assert_eq!(state.reflog.entries.len(), 2);
    }

    #[test]
    fn reflog_selection_moves_clamps_and_reveals() {
        let mut state = reflog_state(None, vec![entry('a', true), entry('b', true)]);
        state.resolve_reflog_selection();
        assert!(matches!(
            state.view,
            ViewState::Reflog {
                selected: Some(0),
                ..
            }
        ));
        assert!(state.move_reflog_selection(1));
        state.reveal_selected_reflog(1);
        assert!(matches!(
            state.view,
            ViewState::Reflog {
                selected: Some(1),
                scroll: 1,
                ..
            }
        ));
        assert!(!state.move_reflog_selection(1));
        state.move_reflog_selection(-5);
        state.reveal_selected_reflog(4);
        assert!(matches!(
            state.view,
            ViewState::Reflog {
                selected: Some(0),
                scroll: 0,
                ..
            }
        ));
        state.reflog.entries.clear();
        state.resolve_reflog_selection();
        assert!(matches!(
            state.view,
            ViewState::Reflog {
                selected: None,
                scroll: 0,
                ..
            }
        ));
    }
    #[test]
    fn reflog_reload_reselects_by_selector_and_growth_offset() {
        let mut a = entry('a', true);
        a.selector = "HEAD@{0}".to_string();
        let mut b = entry('b', true);
        b.selector = "HEAD@{1}".to_string();
        let mut state = reflog_state(Some(1), vec![a.clone(), b.clone()]);
        state.reflog.newest = Some(head(&a));
        let pending = state.capture_reflog_selection().unwrap();
        assert!(pending.sha.starts_with("bbbb"));
        assert_eq!(pending.index, 1);

        // Reflog grew: old newest `a` moved to index 1, so the selected
        // offset 1 relative to `a` is now index 2.
        let mut c = entry('c', true);
        c.selector = "HEAD@{0}".to_string();
        let mut a_new = a.clone();
        a_new.selector = "HEAD@{1}".to_string();
        let mut b_new = b.clone();
        b_new.selector = "HEAD@{2}".to_string();
        state.reflog.newest = Some(head(&c));
        state.reflog.entries = vec![c, a_new, b_new];
        state.restore_reflog_selection(Some(pending));
        assert!(matches!(
            state.view,
            ViewState::Reflog {
                selected: Some(2),
                ..
            }
        ));

        // Rewritten reflog: old newest is gone, fall back to the old index.
        let mut state = reflog_state(Some(1), vec![a.clone(), b]);
        state.reflog.newest = Some(head(&a));
        let pending = state.capture_reflog_selection();
        let mut c = entry('c', true);
        c.selector = "HEAD@{0}".to_string();
        let mut d = entry('d', true);
        d.selector = "HEAD@{1}".to_string();
        let mut e = entry('e', true);
        e.selector = "HEAD@{2}".to_string();
        state.reflog.newest = Some(head(&c));
        state.reflog.entries = vec![c, d, e];
        state.restore_reflog_selection(pending);
        assert!(matches!(
            state.view,
            ViewState::Reflog {
                selected: Some(1),
                ..
            }
        ));

        // Unchanged reflog with identical entries: match by (selector, sha)
        // rather than the first (sha, message) row.
        let mut identical: Vec<ReflogEntry> = (0..4)
            .map(|index| {
                let mut item = entry('a', true);
                item.selector = format!("HEAD@{{{index}}}");
                item
            })
            .collect();
        let mut state = reflog_state(Some(2), identical.clone());
        state.reflog.newest = Some(head(&identical[0]));
        let pending = state.capture_reflog_selection().unwrap();
        state.reflog.entries = std::mem::take(&mut identical);
        state.restore_reflog_selection(Some(pending));
        assert!(matches!(
            state.view,
            ViewState::Reflog {
                selected: Some(2),
                ..
            }
        ));
    }

    #[test]
    fn reflog_append_keeps_duplicates_and_selectors_as_returned() {
        let mut state = reflog_state(Some(0), vec![entry('a', true)]);
        let mut duplicate = entry('a', true);
        duplicate.selector = "HEAD@{1}".to_string();
        let mut next = entry('a', true);
        next.selector = "HEAD@{2}".to_string();
        state.append_reflog_entries(vec![duplicate, next]);
        assert_eq!(state.reflog.entries.len(), 3);
        assert_eq!(state.reflog.entries[0].selector, "HEAD@{0}");
        assert_eq!(state.reflog.entries[1].selector, "HEAD@{1}");
        assert_eq!(state.reflog.entries[2].selector, "HEAD@{2}");
        assert!(
            state
                .reflog
                .entries
                .iter()
                .all(|e| e.sha == state.reflog.entries[0].sha)
        );
    }

    #[test]
    fn reflog_append_between_pages_reloads_without_duplicates_or_gaps() {
        let mut a = entry('a', true);
        a.selector = "HEAD@{0}".to_string();
        let mut b = entry('b', true);
        b.selector = "HEAD@{1}".to_string();
        let mut state = reflog_state(Some(1), vec![a.clone(), b.clone()]);
        state.reflog.newest = Some(head(&a));
        state.reflog.has_more = true;
        let pending = state.capture_reflog_selection();

        // A new commit `c` lands while the page at skip 2 is in flight.
        let mut c = entry('c', true);
        c.selector = "HEAD@{0}".to_string();
        let mut a_new = a.clone();
        a_new.selector = "HEAD@{1}".to_string();
        let mut b_new = b.clone();
        b_new.selector = "HEAD@{2}".to_string();
        let stale = page(vec![b_new.clone()], false, Some(head(&c)));
        assert!(
            apply_reflog_page(&mut state, 0, 2, stale),
            "a changed newest entry must request a page-0 reload"
        );
        assert_eq!(state.reflog.entries.len(), 2, "stale page must not append");
        assert!(state.reflog.answered_pages.contains(&2));

        state.bump_generation();
        state.reflog.pending_selection = pending;
        let generation = state.generation;
        let fresh = page(
            vec![c.clone(), a_new.clone(), b_new.clone()],
            false,
            Some(head(&c)),
        );
        assert!(!apply_reflog_page(&mut state, generation, 0, fresh));
        let shas: Vec<&str> = state
            .reflog
            .entries
            .iter()
            .map(|entry| entry.sha.as_str())
            .collect();
        assert_eq!(
            shas,
            vec![c.sha.as_str(), a.sha.as_str(), b.sha.as_str()],
            "reload replaces the list without duplicates or gaps"
        );
        let selectors: Vec<&str> = state
            .reflog
            .entries
            .iter()
            .map(|entry| entry.selector.as_str())
            .collect();
        assert_eq!(selectors, vec!["HEAD@{0}", "HEAD@{1}", "HEAD@{2}"]);
        assert!(matches!(
            state.view,
            ViewState::Reflog {
                selected: Some(2),
                ..
            }
        ));
    }

    #[test]
    fn reflog_empty_page_stops_paging_and_preserves_selectors() {
        let mut a = entry('a', true);
        a.selector = "HEAD@{0}".to_string();
        let mut state = reflog_state(Some(0), vec![a.clone()]);
        state.reflog.newest = Some(head(&a));
        state.reflog.has_more = true;

        let empty = page(Vec::new(), true, Some(head(&a)));
        assert!(!apply_reflog_page(&mut state, 0, 1, empty));
        assert!(!state.reflog.has_more, "an empty page stops load-more");
        assert!(state.reflog.answered_pages.contains(&1));
        assert!(state.reflog.error.is_none());

        let mut b = entry('b', true);
        b.selector = "HEAD@{1}".to_string();
        let next = page(vec![b.clone()], true, Some(head(&a)));
        assert!(!apply_reflog_page(&mut state, 0, 2, next));
        let selectors: Vec<&str> = state
            .reflog
            .entries
            .iter()
            .map(|entry| entry.selector.as_str())
            .collect();
        assert_eq!(selectors, vec!["HEAD@{0}", "HEAD@{1}"]);
    }

    #[test]
    fn reflog_ref_outcome_switches_ref_and_resets_entries() {
        let mut state = reflog_state(Some(1), vec![entry('a', true), entry('b', true)]);
        let writer = ops::GitWriter::spawn();
        ops::finish_dialog(
            &mut state,
            ops::DialogOutcome::ReflogRef {
                ref_name: "refs/heads/main".to_string(),
            },
            &writer,
            Instant::now(),
        );
        assert!(matches!(
            &state.view,
            ViewState::Reflog { ref_name, selected: None, scroll: 0 }
                if ref_name == "refs/heads/main"
        ));
        assert!(state.reflog.entries.is_empty());
        assert_eq!(state.reflog.ref_name, None);
    }
}
