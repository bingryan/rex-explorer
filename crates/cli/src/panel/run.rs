use super::*;

use rex_explorer_plugin_api::view::{ViewAction, ViewActionArgs};

/// Set when the pane receives SIGHUP/SIGTERM so the loop exits promptly.
static TERMINATE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Kill any open menu dialog and ask the loop to exit. The handler only uses
/// atomics and `kill(2)`, both async-signal-safe.
extern "C" fn on_terminate(_: libc::c_int) {
    TERMINATE.store(true, std::sync::atomic::Ordering::Relaxed);
    super::native_menu::kill_active_dialog();
}

/// Runtime options for one panel process.
pub struct PanelRunOptions<'a> {
    pub project_ref: Option<String>,
    pub refresh: Option<u64>,
    pub color: ColorMode,
    pub data_dir: &'a std::path::Path,
    pub session_id: Option<&'a str>,
    pub ensure_tabs: bool,
    pub side: PanelSide,
    pub initial_view: PanelView,
    pub files_size: FilesSize,
    pub files_dim_ignored: bool,
}

/// Per-view scroll offsets: each scrolling view keeps its own position, so
/// switching to Tab2/Tab3 starts at that view's offset instead of inheriting
/// Tab1's.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct ScrollOffsets {
    terminal: usize,
    files: usize,
    git: usize,
    plugins: usize,
}

impl ScrollOffsets {
    fn slot_mut(&mut self, view: PanelView) -> Option<&mut usize> {
        match view {
            PanelView::Terminal => Some(&mut self.terminal),
            PanelView::Files => Some(&mut self.files),
            PanelView::Git => Some(&mut self.git),
            PanelView::Plugins => Some(&mut self.plugins),
        }
    }

    pub(crate) fn get(&self, view: PanelView) -> usize {
        match view {
            PanelView::Terminal => self.terminal,
            PanelView::Files => self.files,
            PanelView::Git => self.git,
            PanelView::Plugins => self.plugins,
        }
    }

    pub(crate) fn set(&mut self, view: PanelView, offset: usize) {
        if let Some(slot) = self.slot_mut(view) {
            *slot = offset;
        }
    }

    pub(crate) fn adjust(&mut self, view: PanelView, delta: isize) {
        let Some(offset) = self.slot_mut(view) else {
            return;
        };
        *offset = if delta >= 0 {
            offset.saturating_add(delta as usize)
        } else {
            offset.saturating_sub(delta.unsigned_abs())
        };
    }

    pub(crate) fn clamp(&mut self, view: PanelView, max_scroll: usize) {
        if let Some(slot) = self.slot_mut(view) {
            *slot = (*slot).min(max_scroll);
        }
    }
}

/// Recomputes the Files scroll offset so the row with `rel` stays on the same
/// screen row after the tree rebuilds (expanding a folder or a refresh that
/// inserts rows above it). `None` when the row no longer exists.
pub(crate) fn files_offset_keeping_row(
    rows: &[FileRow],
    rel: &str,
    screen_row: usize,
    fixed_rows: usize,
) -> Option<usize> {
    let index = rows.iter().position(|row| row.rel == rel)?;
    let content_row = screen_row.saturating_sub(fixed_rows);
    Some(index.saturating_sub(content_row))
}

/// Resets the Files scroll offset when the tree's root changes (the terminal
/// `cd` re-roots the tree). Returns true when it reset.
pub(crate) fn reset_files_scroll_on_reroot(
    scroll: &mut ScrollOffsets,
    previous_root: &mut Option<std::path::PathBuf>,
    root: &Option<std::path::PathBuf>,
) -> bool {
    if previous_root.as_ref() == root.as_ref() {
        return false;
    }
    *previous_root = root.clone();
    scroll.set(PanelView::Files, 0);
    true
}

/// Result of applying pointer motion to the panel's hover state.
struct HoverUpdate {
    pointer_shape: &'static str,
    pointer_changed: bool,
    redraw: bool,
}

fn submit_native_menu(
    menu_dialog: &mut MenuDialogState,
    worker: &NativeMenuWorker,
    action_notice: &mut Option<(String, std::time::Instant)>,
    job: NativeMenuJob,
) {
    if let Err(notice) = menu_dialog.submit(worker, job) {
        *action_notice = Some((notice.to_string(), std::time::Instant::now()));
    }
}

/// Sanitize a plugin-derived notice before it reaches a notice or stderr.
pub(crate) fn plugin_notice_text(text: &str) -> String {
    crate::render::sanitize_plugin_text(text)
}

/// True while Tab4 is showing and at least one v2 view is installed; only then
/// is the focused-terminal context worth resolving.
fn plugin_context_active(view: PanelView, view_worker: &PluginViewWorker) -> bool {
    if view != PanelView::Plugins {
        return false;
    }
    let shared = view_worker.shared();
    let guard = shared.lock().unwrap_or_else(|error| error.into_inner());
    !guard.views.is_empty()
}

/// Deferred plugin-menu outcome applied once the frame model is available.
enum ReadyPluginAction {
    Chosen {
        plugin_id: String,
        view_id: String,
        row_id: Option<String>,
        action: ViewAction,
    },
    Run {
        plugin_id: String,
        view_id: String,
        row_id: Option<String>,
        input_value: Option<String>,
        choice_id: Option<String>,
        action: ViewAction,
    },
}

/// Verify a menu effect still belongs to the view selected in Tab4. A view
/// switch while a menu or dialog was open must not run the action against the
/// wrong view (nor let a substituted action bypass its declared confirm).
pub(crate) fn plugin_ready_action(
    panel: &PluginViewPanel,
    plugin_id: &str,
    view_id: &str,
    action: ViewAction,
) -> Result<ViewAction, &'static str> {
    if panel.shows_view(plugin_id, view_id) {
        Ok(action)
    } else {
        Err("plugin view changed; action cancelled")
    }
}

/// Ask for an action's dialogs first when it declares any, otherwise run it.
#[allow(clippy::too_many_arguments)]
fn submit_plugin_action(
    plugin_id: &str,
    view_id: &str,
    row_id: Option<&str>,
    action: &ViewAction,
    view_worker: &PluginViewWorker,
    plugin_action_worker: &PluginActionWorker,
    menu_dialog: &mut MenuDialogState,
    native_menu_worker: &NativeMenuWorker,
    action_notice: &mut Option<(String, std::time::Instant)>,
    plugin_inflight: &mut usize,
) {
    if action.confirm.is_some() || action.input.is_some() || action.choices.is_some() {
        let job = NativeMenuJob::PluginActionDialog {
            plugin_id: plugin_id.to_string(),
            view_id: view_id.to_string(),
            row_id: row_id.map(str::to_string),
            action: action.clone(),
        };
        submit_native_menu(menu_dialog, native_menu_worker, action_notice, job);
        return;
    }
    dispatch_plugin_action(
        plugin_id,
        view_id,
        row_id,
        &action.id,
        None,
        None,
        view_worker,
        plugin_action_worker,
        action_notice,
        plugin_inflight,
    );
}

/// Resolve the action bound to `key` from the panel model and submit it,
/// returning the target to select. This bypasses rendered hit spans: row
/// actions render no per-action span, so keyboard dispatch must not depend on
/// what the renderer drew.
#[allow(clippy::too_many_arguments)]
pub(crate) fn dispatch_plugin_key(
    panel: &PluginViewPanel,
    selected_row: Option<&str>,
    key: char,
    view_worker: &PluginViewWorker,
    plugin_action_worker: &PluginActionWorker,
    menu_dialog: &mut MenuDialogState,
    native_menu_worker: &NativeMenuWorker,
    action_notice: &mut Option<(String, std::time::Instant)>,
    plugin_inflight: &mut usize,
) -> Option<PanelTarget> {
    let target = plugin_action_for_key(panel, selected_row, key)?;
    let (plugin_id, view_id, row_id, action) = match &target {
        PanelTarget::PluginAction {
            plugin_id,
            view_id,
            row_id,
            action_id,
        } => {
            let action = match row_id {
                Some(row_id) => plugin_row_action(panel, row_id, action_id).cloned(),
                None => plugin_toolbar_action(panel, action_id).cloned(),
            };
            (plugin_id, view_id, row_id.as_deref(), action)
        }
        PanelTarget::PluginToolbar {
            plugin_id,
            view_id,
            action_id,
        } => (
            plugin_id,
            view_id,
            None,
            plugin_toolbar_action(panel, action_id).cloned(),
        ),
        _ => return None,
    };
    let action = action?;
    submit_plugin_action(
        plugin_id,
        view_id,
        row_id,
        &action,
        view_worker,
        plugin_action_worker,
        menu_dialog,
        native_menu_worker,
        action_notice,
        plugin_inflight,
    );
    Some(target)
}

/// Run-loop key dispatch: resolve the key against the currently selected
/// target, submit it, and return the selection to keep. A row action keeps its
/// `PluginRow` selected so the next key on the same row still resolves;
/// toolbar actions leave the selection unchanged.
#[allow(clippy::too_many_arguments)]
pub(crate) fn dispatch_plugin_key_for_selection(
    panel: &PluginViewPanel,
    selected: Option<&PanelTarget>,
    key: char,
    view_worker: &PluginViewWorker,
    plugin_action_worker: &PluginActionWorker,
    menu_dialog: &mut MenuDialogState,
    native_menu_worker: &NativeMenuWorker,
    action_notice: &mut Option<(String, std::time::Instant)>,
    plugin_inflight: &mut usize,
) -> Option<Option<PanelTarget>> {
    let selected_row = match selected {
        Some(PanelTarget::PluginRow { row_id, .. }) => Some(row_id.as_str()),
        Some(PanelTarget::PluginAction {
            row_id: Some(row_id),
            ..
        }) => Some(row_id.as_str()),
        _ => None,
    };
    let target = dispatch_plugin_key(
        panel,
        selected_row,
        key,
        view_worker,
        plugin_action_worker,
        menu_dialog,
        native_menu_worker,
        action_notice,
        plugin_inflight,
    )?;
    let selected = match target {
        PanelTarget::PluginAction {
            plugin_id,
            view_id,
            row_id: Some(row_id),
            ..
        } => Some(PanelTarget::PluginRow {
            plugin_id,
            view_id,
            row_id,
        }),
        _ => selected.cloned(),
    };
    Some(selected)
}

#[allow(clippy::too_many_arguments)]
fn dispatch_plugin_action(
    plugin_id: &str,
    view_id: &str,
    row_id: Option<&str>,
    action_id: &str,
    input_value: Option<String>,
    choice_id: Option<String>,
    view_worker: &PluginViewWorker,
    plugin_action_worker: &PluginActionWorker,
    action_notice: &mut Option<(String, std::time::Instant)>,
    plugin_inflight: &mut usize,
) {
    let context = view_worker
        .shared()
        .lock()
        .map(|guard| guard.context.clone())
        .unwrap_or_default();
    let args = ViewActionArgs {
        view_id: view_id.to_string(),
        row_id: row_id.map(str::to_string),
        action_id: action_id.to_string(),
        input_value,
        choice_id,
        context,
    };
    let job = PluginActionJob {
        plugin_id: plugin_id.to_string(),
        args,
    };
    if plugin_action_worker.submit(job) {
        *plugin_inflight += 1;
    } else {
        *action_notice = Some((
            "could not start the plugin action".to_string(),
            std::time::Instant::now(),
        ));
    }
}

/// The frame row of the hit under `click`, if any.
fn hit_row_at(hits: &[HitRow], click: crate::mouse::Click) -> Option<usize> {
    hits.iter()
        .find(|hit| hit.covers(click.row, click.col))
        .map(|hit| hit.row)
}

/// Update the pointer shape and decide whether the hovered hit row changed.
/// Only a row change needs a repaint (the bold tail-row highlight follows
/// the row); motion within one row only updates the pointer cell.
fn hover_update(
    hits: &[HitRow],
    click: crate::mouse::Click,
    pointer_shape: &'static str,
    hover_row: Option<usize>,
) -> HoverUpdate {
    let row = hit_row_at(hits, click);
    let desired = if row.is_some() { "pointer" } else { "default" };
    HoverUpdate {
        pointer_shape: desired,
        pointer_changed: desired != pointer_shape,
        redraw: row != hover_row,
    }
}

/// CLI entry for `panel [--project <ID_OR_NAME>] [--refresh N] [--color …]`.
/// Same loop shape as `render::run_status_with_sections`; the frame is the
/// composed panel instead of the bare status model.
pub fn run_panel(
    registry: &Registry,
    options: PanelRunOptions<'_>,
    sections: impl Fn(&Project) -> Vec<rex_explorer_plugin_api::SectionContribution>,
) -> anyhow::Result<()> {
    run_panel_with_client(
        registry,
        options,
        sections,
        std::sync::Arc::new(SystemRexClient),
    )
}

/// Same loop as `run_panel`, with the Rex operations injected. Tests use a
/// fake client to exercise the event loop without spawning `rex`.
pub(crate) fn run_panel_with_client(
    registry: &Registry,
    options: PanelRunOptions<'_>,
    sections: impl Fn(&Project) -> Vec<rex_explorer_plugin_api::SectionContribution>,
    rex_client: std::sync::Arc<dyn RexClient>,
) -> anyhow::Result<()> {
    let PanelRunOptions {
        project_ref,
        refresh,
        color,
        data_dir,
        session_id,
        ensure_tabs,
        side,
        initial_view,
        files_size,
        files_dim_ignored,
    } = options;
    // A panel started from a session layout has no id to pass — the session
    // does not exist yet when its layout is built. It asks Rex which session
    // its own pane belongs to, so `--session` stays what it was: the
    // override for callers that already know.
    let discovered;
    let session_id: Option<&str> = match session_id.filter(|id| !id.trim().is_empty()) {
        Some(id) => Some(id),
        None => {
            discovered = discover_session();
            discovered.as_deref()
        }
    };
    let colorize = color.resolve(io::stdout().is_terminal());
    let choice = crate::appearance::configured_choice();
    let initial_theme = choice.initial_theme();
    let base_palette = crate::git_palette::Palette::detect(colorize);
    let mut side = side;
    // Rex's Kitty graphics support lets each window row show its real native
    // logo asset. Pipe/plain runs and other terminals keep the text glyphs.
    let kitty_logos = crate::kitty::enabled(io::stdout().is_terminal(), colorize);
    let sidebar_sections = load_sidebar_sections(&data_dir.join("config.toml"));
    let synchronized = crate::render::synchronized_output(io::stdout().is_terminal());
    let stdout = io::stdout();
    let mut out = stdout.lock();
    // The effective selection, per frame: an explicit --project wins; else
    // the selection a palette action stored for this session; else recency.
    let effective = |explicit: &Option<String>| -> Option<String> {
        explicit
            .clone()
            .or_else(|| read_selection(data_dir, session_id))
    };
    match refresh {
        None => {
            let project_ref = effective(&project_ref);
            let mut model = build_panel_model(
                registry,
                project_ref.as_deref(),
                list_sessions(session_id),
                sections,
            )?;
            model.view = initial_view;
            if initial_view == PanelView::Plugins {
                let (views, installed) =
                    scan_installed(data_dir, &data_dir.join("database.sqlite"));
                let unapproved_env = views
                    .first()
                    .and_then(|installed_view| {
                        installed
                            .iter()
                            .find(|summary| summary.id == installed_view.plugin_id)
                    })
                    .map(|summary| summary.missing_env.clone())
                    .unwrap_or_default();
                model.plugin_views = PluginViewPanel {
                    selected: Some(0),
                    views,
                    entry: None,
                    installed,
                    unapproved_env,
                };
                model.view = model.plugin_views.resolve_view(model.view);
            }
            if initial_view == PanelView::Files {
                // A one-shot render has no clicks to open folders with, so
                // the top level is what it shows.
                model.files = match workspace_root(registry, project_ref.as_deref(), session_id) {
                    Some(root) => build_file_tree(root, &Default::default()),
                    None => FileTree::default(),
                };
                model.files.files_size = files_size;
                model.files.dim_ignored = files_dim_ignored;
            }
            if initial_view == PanelView::Git {
                let mut git_cache = GitHeaderCache::new();
                model.git =
                    git_cache.refresh(workspace_root(registry, project_ref.as_deref(), session_id));
            }
            let rule_width = panel_rule_width().unwrap_or(DIVIDER_WIDTH);
            let collapsed = HashSet::from(["plugins:installed".to_string()]);
            let project_open = HashMap::new();
            let frame = render_panel_frame_with_logos_and_status_and_sections(
                &model,
                colorize,
                rule_width,
                None,
                &collapsed,
                &project_open,
                0,
                kitty_logos,
                &crate::history::recent_history(20),
                None,
                base_palette.with_theme(initial_theme),
                None,
                &sidebar_sections,
            );
            crate::render::begin_synchronized(&mut out, synchronized)?;
            if kitty_logos {
                out.write_all(crate::kitty::upload_commands(initial_theme).as_bytes())?;
            }
            writeln!(out, "{}", frame.text)?;
            crate::render::end_synchronized(&mut out, synchronized)?;
        }
        Some(secs) => {
            let secs = secs.max(1);
            std::thread::scope(|scope| -> anyhow::Result<()> {
                let mut prev_lines = 0usize;
                // Mouse mode, clicks, and the memory-only fold set live for the
                // whole refresh loop (docs/panel-mouse.md). Mouse mode is only
                // enabled on a real terminal: a piped `panel --refresh` has no
                // one to click, and writing DECSET there would be noise in a log.
                let mouse = if io::stdout().is_terminal() {
                    crate::mouse::MouseMode::enable().ok()
                } else {
                    None
                };
                let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
                TERMINATE.store(false, std::sync::atomic::Ordering::Relaxed);
                // SAFETY: the handler only stores atomics and kills the dialog
                // child process group, both async-signal-safe.
                unsafe {
                    libc::signal(
                        libc::SIGHUP,
                        on_terminate as *const () as libc::sighandler_t,
                    );
                    libc::signal(
                        libc::SIGTERM,
                        on_terminate as *const () as libc::sighandler_t,
                    );
                }
                // Clicks arrive on a channel, not a queue: the wait between ticks
                // is a `recv_timeout` on it, so a click wakes the loop at once
                // instead of waiting out the tick. The sender is bound here (and
                // only moved into the reader when there is one) so a panel run
                // without a reader — piped, not a tty — never sees the channel
                // disconnect and spin.
                let (input_tx, input_rx) = std::sync::mpsc::channel::<crate::mouse::PanelInput>();
                let action_worker = ActionWorker::spawn(rex_client, input_tx.clone());
                let view_worker = PluginViewWorker::spawn(
                    session_id.map(str::to_string),
                    data_dir.to_path_buf(),
                    data_dir.join("database.sqlite"),
                    input_tx.clone(),
                    stop.clone(),
                );
                let plugin_action_worker = PluginActionWorker::spawn(
                    data_dir.to_path_buf(),
                    data_dir.join("database.sqlite"),
                    input_tx.clone(),
                );
                let dir_size_worker = DirSizeWorker::spawn(input_tx.clone(), stop.clone());
                let ignore_worker = if files_dim_ignored {
                    Some(IgnoreWorker::spawn(input_tx.clone(), stop.clone()))
                } else {
                    None
                };
                let mut ignore_rules: Option<std::sync::Arc<IgnoreRules>> = None;
                let mut dir_size_sizes: std::sync::Arc<
                    std::collections::HashMap<std::path::PathBuf, DirSize>,
                > = std::sync::Arc::new(std::collections::HashMap::new());
                let mut dir_key_cache = super::dir_size::DirKeyCache::new();
                let mut dir_size_generation = 0u64;
                let mut dir_size_root: Option<std::path::PathBuf> = None;
                let mut dir_size_raw_root: Option<std::path::PathBuf> = None;
                let native_menu_worker = NativeMenuWorker::spawn(
                    scope,
                    registry,
                    session_id.map(str::to_string),
                    input_tx.clone(),
                );
                let mut ready_project_effects: Vec<ProjectMenuEffect> = Vec::new();
                let mut ready_file_effects: Vec<FileMenuEffect> = Vec::new();
                let mut ready_worktree_effects: Vec<WorktreeMenuEffect> = Vec::new();
                let mut ready_branch_effects: Vec<BranchMenuEffect> = Vec::new();
                let mut ready_stash_effects: Vec<StashMenuEffect> = Vec::new();
                let mut ready_tag_effects: Vec<TagMenuEffect> = Vec::new();
                let mut ready_submodule_effects: Vec<SubmoduleMenuEffect> = Vec::new();
                let mut menu_dialog = MenuDialogState::new();
                let mut appearance_probe = crate::appearance::AppearanceProbe::new(choice);
                if mouse.is_some() {
                    crate::mouse::spawn_input_reader(
                        stop.clone(),
                        input_tx.clone(),
                        appearance_probe.pending_flag(),
                    );
                }
                let mut git_palette = base_palette.with_theme(appearance_probe.theme());
                if mouse.is_some() && appearance_probe.begin_query(std::time::Instant::now()) {
                    let _ = out.write_all(crate::appearance::QUERY_BACKGROUND);
                    let _ = out.flush();
                }
                // Transcript history is scanned off the render loop. The worker
                // reuses its per-file cache and wakes the panel when fresh rows
                // are ready, so a cold or large transcript directory never blocks
                // clicks or repainting.
                let history_slot: std::sync::Arc<
                    std::sync::Mutex<Option<crate::history::HistoryFeed>>,
                > = std::sync::Arc::new(std::sync::Mutex::new(None));
                {
                    let slot = history_slot.clone();
                    let stop_bg = stop.clone();
                    let wake = input_tx.clone();
                    std::thread::spawn(move || {
                        let mut scanner = crate::history::HistoryScanner::new();
                        let mut last_feed: Option<crate::history::HistoryFeed> = None;
                        loop {
                            if stop_bg.load(std::sync::atomic::Ordering::Relaxed) {
                                return;
                            }
                            if let Some(feed) = scanner.recent_history(20) {
                                let changed = last_feed.as_ref() != Some(&feed);
                                last_feed = Some(feed.clone());
                                if changed {
                                    if let Ok(mut guard) = slot.lock() {
                                        *guard = Some(feed);
                                    }
                                    if wake.send(crate::mouse::PanelInput::Wake).is_err() {
                                        break;
                                    }
                                }
                            }
                            for _ in 0..8 {
                                if stop_bg.load(std::sync::atomic::Ordering::Relaxed) {
                                    return;
                                }
                                std::thread::sleep(std::time::Duration::from_millis(250));
                            }
                        }
                    });
                }
                let mut collapsed: HashSet<String> =
                    HashSet::from(["plugins:installed".to_string()]);
                // Project repository expansion is memory-only, like session folds.
                let mut project_open: HashMap<String, bool> = HashMap::new();
                // Scroll offsets per view (rows into the SESSIONS/PROJECTS or
                // Tab3 content); wheel notches adjust the active view's offset.
                let mut scroll = ScrollOffsets::default();
                // The view and the file tree's own state are memory-only, like
                // the fold set: a panel restarted comes back on the terminal
                // view with no folders open, which is the sane default.
                let mut view = initial_view;
                let mut expanded: std::collections::HashSet<String> =
                    std::collections::HashSet::new();
                // The Files tree root seen on the previous frame; a change means
                // the terminal re-rooted the tree (`cd`), so the offset resets.
                let mut files_root: Option<std::path::PathBuf> = None;
                // The clicked tree row, kept at the same screen row after the
                // tree rebuilds from an expand/collapse.
                let mut files_anchor: Option<(String, usize)> = None;
                // A click on a project updates both the stored selection and this
                // process's explicit choice, so selecting still works when the
                // panel was started with --project.
                let mut explicit_ref = project_ref.clone();
                let mut shown: Option<ShownFile> = None;
                // Last tree that built cleanly, so a transient refresh failure
                // (a directory mid-replace, a race) keeps the rows on screen.
                let mut last_tree: Option<FileTree> = None;
                // The terminal hidden while the viewer fills the content area;
                // the terminal icon puts it back.
                let mut hidden_terminal: Option<String> = None;
                // Clicks woken out of the tick wait, awaiting the pass's drain.
                let mut carried: Vec<crate::mouse::PanelInput> = Vec::new();
                // The tab backfill: with `--ensure-tabs`, a panel whose own tab
                // is present opens a panel in every other tab that lacks one.
                // Rex's "New Tab" makes a bare shell; a structural event from
                // the leader's watcher (window/block created, closed, removed,
                // tab switched) runs the check immediately, so a new tab gets
                // its sidebar within one wakeup. The timed interval below is
                // the fallback for when the event stream is down — the check
                // itself is idempotent (skips tabs that already have a panel),
                // so at worst it costs two `rex` calls it did not need.
                let share = 0.28f64;
                let mut ensure_due = ensure_tabs;
                let mut last_ensure = std::time::Instant::now();
                // The fallback cadence: every full refresh interval, same
                // worst-case guarantee the per-tick version gave.
                let ensure_every = std::time::Duration::from_secs(secs.max(1));
                // Last pane geometry and theme the images were uploaded for,
                // plus the number of painted frames since that upload. Starts at
                // the period so the first frame always uploads even if
                // `terminal_size()` returns None.
                let mut kitty_upload = crate::kitty::UploadState::new();
                // One leader per Rex session polls the live session list; the
                // other panels read its snapshot (written after every poll).
                let mut session_refresh = SessionRefresh::new();
                let mut event_watch: crate::events::EventWatch<crate::events::RexEvents> =
                    crate::events::EventWatch::new();
                // Keyboard selection (a target from the last frame) and the last
                // pointer position, used for the hand pointer and arrow keys.
                let mut selected: Option<PanelTarget> = None;
                let mut action_gate = ActionGate::new();
                let mut help_open = false;
                let mut mouse_at: Option<crate::mouse::Click> = None;
                let mut pointer_shape: &'static str = "default";
                let mut last_hits: Vec<HitRow>;
                let mut history = crate::history::HistoryFeed::default();
                // Transient footer notice for failed external actions.
                let mut action_notice: Option<(String, std::time::Instant)> = None;
                // Tab4 plugin views: selected view index, the last active view
                // sent to the worker, the last context key, and in-flight
                // plugin action count ("running…").
                let mut plugin_view_index: Option<usize> = None;
                let mut last_plugin_active: Option<Option<(String, String)>> = None;
                let mut last_plugin_context: Option<Option<String>> = None;
                let mut plugin_inflight: usize = 0;
                let mut ready_plugin_actions: Vec<ReadyPluginAction> = Vec::new();
                let mut ready_plugin_settings: Vec<String> = Vec::new();
                // Tab3/Files repository resolution and the Git header probe run
                // on a background worker; the render loop only reads its snapshot.
                let git_shared: std::sync::Arc<std::sync::Mutex<super::git_view::PanelGitShared>> =
                    std::sync::Arc::new(std::sync::Mutex::new(
                        super::git_view::PanelGitShared::default(),
                    ));
                {
                    let initial_project = effective(&explicit_ref);
                    let mut guard = git_shared.lock().unwrap_or_else(|e| e.into_inner());
                    guard.project_ref = initial_project.clone();
                    guard.fallback_root = project_root(registry, initial_project.as_deref());
                    guard.root = workspace_root(registry, initial_project.as_deref(), session_id)
                        .or_else(|| std::env::current_dir().ok());
                }
                let git_worker = super::git_view::PanelGitWorker::spawn(
                    session_id.map(str::to_string),
                    git_shared.clone(),
                    input_tx.clone(),
                    stop.clone(),
                );
                let mut last_bg_view = view;
                loop {
                    if TERMINATE.load(std::sync::atomic::Ordering::Relaxed) {
                        break;
                    }
                    // Apply finished background Rex actions. A navigation action
                    // starts the debounce window on completion, so clicks that
                    // arrived while it ran are dropped too.
                    while let Some(done) = action_worker.try_recv() {
                        action_gate.complete(&done, std::time::Instant::now());
                        action_notice = None;
                        match done.result {
                            ActionResult::Done { error: Some(error) } => {
                                eprintln!("panel: {}: {error}", done.label);
                                action_notice = Some((
                                    format!("{}: {error}", done.label),
                                    std::time::Instant::now(),
                                ));
                            }
                            ActionResult::Done { error: None } => {}
                            ActionResult::RestoreTerminal {
                                hidden_terminal: hidden,
                                placed,
                            } => {
                                hidden_terminal = hidden;
                                if !placed {
                                    eprintln!("panel: could not restore the terminal pane");
                                    action_notice = Some((
                                        "could not restore the terminal pane".to_string(),
                                        std::time::Instant::now(),
                                    ));
                                }
                            }
                            ActionResult::OpenInViewer {
                                root,
                                rel,
                                hidden_terminal: hidden,
                                opened,
                            } => {
                                hidden_terminal = hidden;
                                if !opened {
                                    // Inline sidebar view is the fallback when
                                    // the viewer could not be opened.
                                    shown = Some(read_shown_file(&root, &rel));
                                }
                            }
                        }
                    }
                    while let Some(done) = plugin_action_worker.try_recv() {
                        plugin_inflight = plugin_inflight.saturating_sub(1);
                        match &done.result {
                            Err(error) => {
                                let notice =
                                    plugin_notice_text(&format!("{}: {error}", done.action_id));
                                eprintln!("panel: plugin action: {notice}");
                                action_notice = Some((notice, std::time::Instant::now()));
                            }
                            Ok(value) => {
                                let effects = done.validate_result(value);
                                let warnings: Vec<String> = effects
                                    .warnings
                                    .iter()
                                    .map(|warning| plugin_notice_text(warning))
                                    .collect();
                                for warning in &warnings {
                                    eprintln!("panel: {warning}");
                                }
                                if let Some(warning) = warnings.first() {
                                    action_notice =
                                        Some((warning.clone(), std::time::Instant::now()));
                                }
                                for notice in &effects.notices {
                                    action_notice =
                                        Some((notice.text.clone(), std::time::Instant::now()));
                                }
                                for url in &effects.open_urls {
                                    if let Err(error) = open_url(url) {
                                        action_notice = Some((error, std::time::Instant::now()));
                                    }
                                }
                                if effects.refresh {
                                    view_worker.refresh_now();
                                }
                                for request in &effects.run_in_pane {
                                    let submitted = action_gate.submit(
                                        &action_worker,
                                        ActionJob::PluginRunInPane {
                                            request: request.clone(),
                                            session_id: session_id.map(str::to_string),
                                            side,
                                        },
                                    );
                                    if !submitted {
                                        action_notice = Some((
                                            "cannot open plugin pane: another action is running"
                                                .to_string(),
                                            std::time::Instant::now(),
                                        ));
                                    }
                                }
                            }
                        }
                    }
                    while let Some(completion) = native_menu_worker.try_recv() {
                        menu_dialog.finish();
                        if let Some(notice) = completion.notice {
                            eprintln!("panel: {notice}");
                            action_notice = Some((notice, std::time::Instant::now()));
                        }
                        match completion.effect {
                            Some(NativeMenuEffect::Project(effect)) => {
                                ready_project_effects.push(effect);
                            }
                            Some(NativeMenuEffect::File(effect)) => {
                                ready_file_effects.push(effect);
                            }
                            Some(NativeMenuEffect::Worktree(effect)) => {
                                ready_worktree_effects.push(effect);
                            }
                            Some(NativeMenuEffect::Branch(effect)) => {
                                ready_branch_effects.push(effect);
                            }
                            Some(NativeMenuEffect::Stash(effect)) => {
                                ready_stash_effects.push(effect);
                            }
                            Some(NativeMenuEffect::Tag(effect)) => {
                                ready_tag_effects.push(effect);
                            }
                            Some(NativeMenuEffect::Submodule(effect)) => {
                                ready_submodule_effects.push(effect);
                            }
                            Some(NativeMenuEffect::PluginActionChosen {
                                plugin_id,
                                view_id,
                                row_id,
                                action_id: _,
                                action,
                            }) => ready_plugin_actions.push(ReadyPluginAction::Chosen {
                                plugin_id,
                                view_id,
                                row_id,
                                action,
                            }),
                            Some(NativeMenuEffect::PluginActionArgs {
                                plugin_id,
                                view_id,
                                row_id,
                                input_value,
                                choice_id,
                                action,
                                ..
                            }) => ready_plugin_actions.push(ReadyPluginAction::Run {
                                plugin_id,
                                view_id,
                                row_id,
                                input_value,
                                choice_id,
                                action,
                            }),
                            Some(NativeMenuEffect::PluginSettingsChanged { plugin_id }) => {
                                ready_plugin_settings.push(plugin_id);
                            }
                            None => {}
                        }
                    }
                    if action_notice
                        .as_ref()
                        .is_some_and(|(_, at)| at.elapsed().as_secs() >= 5)
                    {
                        action_notice = None;
                    }
                    if let Ok(mut slot) = history_slot.lock()
                        && let Some(feed) = slot.take()
                    {
                        history = feed;
                    }
                    while let Some(update) = dir_size_worker.try_recv() {
                        if update.generation == dir_size_generation
                            && dir_size_root.as_ref() == Some(&update.root)
                        {
                            dir_size_sizes = update.sizes;
                        }
                    }
                    if let Some(worker) = &ignore_worker {
                        while let Some(result) = worker.try_recv() {
                            ignore_rules = result.rules;
                        }
                    }
                    if let Some(stored) =
                        session_id.and_then(|sid| read_panel_side(data_dir, Some(sid)))
                    {
                        side = stored;
                    }
                    if ensure_tabs
                        && let Some(sid) = session_id
                        && (ensure_due || last_ensure.elapsed() >= ensure_every)
                    {
                        ensure_every_tab_has_panel(
                            sid,
                            data_dir,
                            secs,
                            share,
                            side,
                            files_size,
                            files_dim_ignored,
                        );
                        ensure_due = false;
                        last_ensure = std::time::Instant::now();
                    }
                    // Read the width every frame (the divider clamps to it);
                    // the redraw itself is width-agnostic (home-anchored), so
                    // it stays correct even when the pane's reported width
                    // disagrees with its real rendering width.
                    let rule_width = panel_rule_width().unwrap_or(DIVIDER_WIDTH);
                    let project_ref = effective(&explicit_ref);
                    {
                        let mut guard = git_shared.lock().unwrap_or_else(|e| e.into_inner());
                        if guard.project_ref != project_ref {
                            guard.project_ref = project_ref.clone();
                            guard.fallback_root = project_root(registry, project_ref.as_deref());
                            guard.root = guard
                                .live_root
                                .clone()
                                .flatten()
                                .or_else(|| guard.fallback_root.clone())
                                .or_else(|| std::env::current_dir().ok());
                            drop(guard);
                            git_worker.trigger();
                        }
                    }
                    {
                        let context_key = project_root(registry, project_ref.as_deref())
                            .map(|root| root.display().to_string());
                        if last_plugin_context.as_ref() != Some(&context_key) {
                            if plugin_context_active(view, &view_worker) {
                                view_worker.context_changed(project_root(
                                    registry,
                                    project_ref.as_deref(),
                                ));
                            }
                            last_plugin_context = Some(context_key);
                        }
                    }
                    if view != last_bg_view {
                        if matches!(view, PanelView::Files | PanelView::Git) {
                            git_worker.trigger();
                        }
                        if view == PanelView::Plugins {
                            view_worker.reload_catalog();
                            plugin_action_worker.reload_catalog();
                        }
                        last_bg_view = view;
                    }
                    {
                        let mut guard = git_shared.lock().unwrap_or_else(|e| e.into_inner());
                        let active =
                            view == PanelView::Git && worktrees_active(&guard.header, &collapsed);
                        if guard.worktrees_active != active {
                            guard.worktrees_active = active;
                            drop(guard);
                            git_worker.trigger();
                        }
                    }
                    let sessions = if io::stdout().is_terminal() {
                        session_refresh.sessions(session_id, data_dir)
                    } else {
                        list_sessions(session_id)
                    };
                    // The panel's own Rex window, from the session snapshot, for
                    // highlighting the workspace state file's selected file.
                    let own_window_id = own_block().and_then(|own| {
                        sessions.as_ref().and_then(|list| {
                            list.iter()
                                .flat_map(|session| session.tabs.iter())
                                .find(|tab| tab.blocks.iter().any(|block| block.block_id == own))
                                .map(|tab| tab.window_id.clone())
                        })
                    });
                    if io::stdout().is_terminal() {
                        event_watch.sync(session_refresh.is_leader(), || {
                            crate::events::RexEvents::spawn(&resolve_rex_bin(), input_tx.clone())
                        });
                    }
                    let mut model =
                        build_panel_model(registry, project_ref.as_deref(), sessions, &sections)?;
                    // The root this frame's tree is built from; a file click
                    // reads against it, never a fresh resolution, since the row
                    // the person clicked belongs to this tree.
                    let mut tree_root: Option<std::path::PathBuf> = None;
                    model.view = view;
                    // Tab4: read the background worker's snapshot; the render
                    // loop never calls a plugin itself.
                    model.plugin_views = {
                        let shared_views = view_worker.shared();
                        let guard = shared_views
                            .lock()
                            .unwrap_or_else(|error| error.into_inner());
                        if guard.views.is_empty() && guard.installed.is_empty() {
                            plugin_view_index = None;
                            PluginViewPanel::default()
                        } else {
                            let index = if guard.views.is_empty() {
                                plugin_view_index = None;
                                None
                            } else {
                                let index = plugin_view_index
                                    .unwrap_or(0)
                                    .min(guard.views.len().saturating_sub(1));
                                plugin_view_index = Some(index);
                                Some(index)
                            };
                            let entry = index.and_then(|index| {
                                let installed = &guard.views[index];
                                let key = ViewKey {
                                    plugin_id: installed.plugin_id.clone(),
                                    view_id: installed.declaration.id.clone(),
                                    repo_root: guard.repo_root.clone(),
                                };
                                guard.entries.get(&key).cloned()
                            });
                            let unapproved_env = index
                                .and_then(|index| {
                                    let plugin_id = &guard.views[index].plugin_id;
                                    guard
                                        .installed
                                        .iter()
                                        .find(|summary| &summary.id == plugin_id)
                                })
                                .map(|summary| summary.missing_env.clone())
                                .unwrap_or_default();
                            PluginViewPanel {
                                views: guard.views.clone(),
                                selected: index,
                                entry,
                                installed: guard.installed.clone(),
                                unapproved_env,
                            }
                        }
                    };
                    view = model.plugin_views.resolve_view(view);
                    {
                        let desired_active = if view == PanelView::Plugins {
                            model.plugin_views.selected_view().map(|installed| {
                                (
                                    installed.plugin_id.clone(),
                                    installed.declaration.id.clone(),
                                )
                            })
                        } else {
                            None
                        };
                        if last_plugin_active.as_ref() != Some(&desired_active) {
                            view_worker.set_active(desired_active.clone());
                            last_plugin_active = Some(desired_active);
                            if view == PanelView::Plugins {
                                view_worker.reload_catalog();
                                plugin_action_worker.reload_catalog();
                            }
                        }
                    }
                    let (bg_root, bg_header) = {
                        let guard = git_shared.lock().unwrap_or_else(|e| e.into_inner());
                        (guard.root.clone(), guard.header.clone())
                    };
                    if view == PanelView::Git {
                        model.git = bg_header;
                        if let GitHeader::Repository(info) = &mut model.git
                            && let Some(window_id) = &own_window_id
                            && let Some(state) =
                                crate::git_workspace::socket::state_for_window(window_id)
                        {
                            super::git_view::apply_workspace_state(info, &state);
                        }
                    }
                    if view == PanelView::Files {
                        // The tree is rebuilt every tick: a file written by the
                        // shell shows up without a restart, and a folder the
                        // person just folded is expanded in the same pass.
                        model.files = match bg_root {
                            Some(root) => {
                                let mut tree =
                                    refresh_file_tree(last_tree.as_ref(), root.clone(), &expanded);
                                if tree.error.is_none() {
                                    last_tree = Some(tree.clone());
                                }
                                tree.shown = shown.clone();
                                tree_root = Some(root);
                                tree
                            }
                            None => FileTree {
                                root: None,
                                ..Default::default()
                            },
                        };
                        model.files.files_size = files_size;
                        model.files.dim_ignored = files_dim_ignored;
                        if let Some(root) = model.files.root.clone() {
                            if dir_size_raw_root.as_ref() != Some(&root) {
                                let canonical =
                                    std::fs::canonicalize(&root).unwrap_or_else(|_| root.clone());
                                dir_size_generation = dir_size_generation.wrapping_add(1);
                                dir_size_root = Some(canonical.clone());
                                dir_size_raw_root = Some(root.clone());
                                dir_size_sizes =
                                    std::sync::Arc::new(std::collections::HashMap::new());
                                dir_key_cache.clear();
                                dir_size_worker.set_root(dir_size_generation, Some(canonical));
                            }
                            if files_size == FilesSize::All
                                && let Some(canonical_root) = dir_size_root.clone()
                            {
                                let mut keys = Vec::with_capacity(model.files.rows.len());
                                let mut expanded_keys = Vec::new();
                                for row in &model.files.rows {
                                    if !row.is_dir {
                                        continue;
                                    }
                                    let key = dir_key_cache.key(&canonical_root, row);
                                    if row.open {
                                        expanded_keys.push(key.clone());
                                    }
                                    keys.push(key);
                                }
                                dir_size_worker.observe(
                                    dir_size_generation,
                                    canonical_root.clone(),
                                    keys.clone(),
                                    expanded_keys,
                                );
                                let mut key_index = 0usize;
                                for row in &mut model.files.rows {
                                    if !row.is_dir {
                                        continue;
                                    }
                                    let key = &keys[key_index];
                                    key_index += 1;
                                    row.dir_size = dir_size_sizes.get(key).copied();
                                }
                            }
                        } else if dir_size_raw_root.take().is_some() {
                            dir_size_generation = dir_size_generation.wrapping_add(1);
                            dir_size_root = None;
                            dir_size_sizes = std::sync::Arc::new(std::collections::HashMap::new());
                            dir_size_worker.set_root(dir_size_generation, None);
                        }
                        if files_dim_ignored {
                            if let Some(canonical_root) = dir_size_root.clone() {
                                let dirs: Vec<std::path::PathBuf> = model
                                    .files
                                    .rows
                                    .iter()
                                    .filter(|row| row.is_dir)
                                    .map(|row| canonical_root.join(&row.rel))
                                    .collect();
                                if let Some(worker) = &ignore_worker {
                                    worker.refresh(canonical_root.clone(), dirs);
                                }
                                apply_ignored(
                                    &mut model.files.rows,
                                    ignore_rules.as_deref(),
                                    &canonical_root,
                                );
                            } else {
                                ignore_rules = None;
                            }
                        } else {
                            ignore_rules = None;
                        }
                        if reset_files_scroll_on_reroot(
                            &mut scroll,
                            &mut files_root,
                            &model.files.root,
                        ) {
                            files_anchor = None;
                        }
                        if let Some((rel, screen_row)) = files_anchor.take()
                            && model.files.shown.is_none()
                            && let Some(offset) = files_offset_keeping_row(
                                &model.files.rows,
                                &rel,
                                screen_row,
                                FILES_TREE_TOP_ROWS,
                            )
                        {
                            scroll.set(PanelView::Files, offset);
                        }
                    }
                    let pane_size = crate::viewer::terminal_size();
                    let pane_height = pane_size.map(|(rows, _)| rows);
                    let status_message: Option<String> = action_notice
                        .as_ref()
                        .map(|(message, _)| message.clone())
                        .or_else(|| (plugin_inflight > 0).then(|| "running…".to_string()));
                    let mut frame = if help_open {
                        render_help_frame_with_logos_and_plugins(
                            colorize,
                            rule_width,
                            pane_height,
                            view,
                            kitty_logos,
                            model.plugin_views.has_tab(),
                        )
                    } else {
                        render_panel_frame_with_logos_and_status_and_sections(
                            &model,
                            colorize,
                            rule_width,
                            pane_height,
                            &collapsed,
                            &project_open,
                            scroll.get(view),
                            kitty_logos,
                            &history,
                            status_message.as_deref(),
                            git_palette,
                            mouse_at.map(|click| (click.row, click.col)),
                            &sidebar_sections,
                        )
                    };
                    // Keep the active view's offset inside the range the last
                    // frame actually had (folds/expansion can shrink content).
                    scroll.clamp(view, frame.max_scroll);
                    // Apply buffered inputs against the frame that is about to be
                    // shown: the hits and the text come from the same render, so a
                    // click can never act on a row that has moved since.
                    let mut pending: Vec<crate::mouse::PanelInput> = Vec::new();
                    // An input the `recv_timeout` below consumed to wake the loop
                    // travels into this pass: it must be applied against this
                    // frame, not dropped because it was already received once.
                    pending.append(&mut carried);
                    while let Ok(input) = input_rx.try_recv() {
                        pending.push(input);
                    }
                    let entries = selectable_entries(&frame);
                    let mut needs_redraw = false;
                    let mut actions: Vec<crate::mouse::PanelInput> = Vec::new();
                    for input in pending {
                        match input {
                            crate::mouse::PanelInput::Hover(click)
                            | crate::mouse::PanelInput::Drag(click) => {
                                let previous =
                                    mouse_at.and_then(|current| hit_row_at(&frame.hits, current));
                                let next = hit_row_at(&frame.hits, click);
                                mouse_at = Some(click);
                                if next != previous {
                                    needs_redraw = true;
                                }
                            }
                            crate::mouse::PanelInput::Focus(true) => {
                                git_worker.status_now();
                                if plugin_context_active(view, &view_worker) {
                                    view_worker.context_changed(project_root(
                                        registry,
                                        project_ref.as_deref(),
                                    ));
                                }
                                if appearance_probe.begin_query(std::time::Instant::now()) {
                                    let _ = out.write_all(crate::appearance::QUERY_BACKGROUND);
                                    let _ = out.flush();
                                }
                            }
                            crate::mouse::PanelInput::Background(rgb) => {
                                if appearance_probe.on_background(rgb, std::time::Instant::now()) {
                                    git_palette = base_palette.with_theme(appearance_probe.theme());
                                    needs_redraw = true;
                                }
                            }
                            crate::mouse::PanelInput::Focus(false)
                            | crate::mouse::PanelInput::Release => {}
                            crate::mouse::PanelInput::Key(key) => {
                                if help_open {
                                    if matches!(
                                        key,
                                        crate::mouse::Key::Escape | crate::mouse::Key::Char('s')
                                    ) {
                                        help_open = false;
                                        needs_redraw = true;
                                    }
                                    continue;
                                }
                                match key {
                                    crate::mouse::Key::Up | crate::mouse::Key::Char('k') => {
                                        if !entries.is_empty() {
                                            let current = selected.as_ref().and_then(|sel| {
                                                entries
                                                    .iter()
                                                    .position(|(_, _, target)| target == sel)
                                            });
                                            let next = current
                                                .map(|index| index.saturating_sub(1))
                                                .unwrap_or(entries.len() - 1);
                                            selected = Some(entries[next].2.clone());
                                            needs_redraw = true;
                                        }
                                    }
                                    crate::mouse::Key::Down | crate::mouse::Key::Char('j') => {
                                        if !entries.is_empty() {
                                            let current = selected.as_ref().and_then(|sel| {
                                                entries
                                                    .iter()
                                                    .position(|(_, _, target)| target == sel)
                                            });
                                            let next = current
                                                .map(|index| (index + 1).min(entries.len() - 1))
                                                .unwrap_or(0);
                                            selected = Some(entries[next].2.clone());
                                            needs_redraw = true;
                                        }
                                    }
                                    crate::mouse::Key::PageUp => {
                                        if matches!(
                                            view,
                                            PanelView::Terminal
                                                | PanelView::Files
                                                | PanelView::Git
                                                | PanelView::Plugins
                                        ) {
                                            scroll.adjust(view, -10);
                                            needs_redraw = true;
                                        }
                                    }
                                    crate::mouse::Key::PageDown => {
                                        if matches!(
                                            view,
                                            PanelView::Terminal
                                                | PanelView::Files
                                                | PanelView::Git
                                                | PanelView::Plugins
                                        ) {
                                            scroll.adjust(view, 10);
                                            needs_redraw = true;
                                        }
                                    }
                                    crate::mouse::Key::Enter => {
                                        if let Some(click) = selected
                                            .as_ref()
                                            .and_then(|target| click_for_target(&frame, target))
                                        {
                                            selected =
                                                hit_at(&frame, click.row, click.col).cloned();
                                            actions.push(crate::mouse::PanelInput::Click(click));
                                            needs_redraw = true;
                                        }
                                    }
                                    crate::mouse::Key::Escape => {
                                        if selected.is_some() {
                                            selected = None;
                                        } else {
                                            let _ = action_gate.submit(
                                                &action_worker,
                                                ActionJob::FocusOwnTerminal {
                                                    session_id: session_id.map(str::to_string),
                                                },
                                            );
                                        }
                                        needs_redraw = true;
                                    }
                                    crate::mouse::Key::Char('s') => {
                                        help_open = true;
                                        selected = None;
                                        needs_redraw = true;
                                    }
                                    crate::mouse::Key::Char('m') => {
                                        let job = selected
                                            .as_ref()
                                            .and_then(|target| menu_target_for(&frame, target))
                                            .and_then(|target| match view {
                                                PanelView::Terminal => project_menu_job_for_target(
                                                    target, &model, registry,
                                                ),
                                                PanelView::Git => {
                                                    worktree_menu_job_for_target(target, &model)
                                                        .or_else(|| {
                                                            branch_menu_job_for_target(
                                                                target, &model,
                                                            )
                                                        })
                                                        .or_else(|| {
                                                            stash_menu_job_for_target(
                                                                target, &model,
                                                            )
                                                        })
                                                        .or_else(|| {
                                                            tag_menu_job_for_target(target, &model)
                                                        })
                                                        .or_else(|| {
                                                            submodule_menu_job_for_target(
                                                                target, &model,
                                                            )
                                                        })
                                                }
                                                PanelView::Plugins => {
                                                    plugin_row_menu_job_for_target(target, &model)
                                                        .or_else(|| {
                                                            plugin_settings_job_for_target(
                                                                target,
                                                                &data_dir.join("database.sqlite"),
                                                            )
                                                        })
                                                }
                                                PanelView::Files => {
                                                    file_menu_job_for_target(target, &model)
                                                }
                                            });
                                        if let Some(job) = job {
                                            submit_native_menu(
                                                &mut menu_dialog,
                                                &native_menu_worker,
                                                &mut action_notice,
                                                job,
                                            );
                                            needs_redraw = true;
                                        }
                                    }
                                    crate::mouse::Key::Char(ch)
                                        if ch.is_ascii_digit() && ch != '0' =>
                                    {
                                        let index = ch.to_digit(10).unwrap_or(1) as usize - 1;
                                        if let Some((row, col, target)) = entries.get(index) {
                                            selected = Some(target.clone());
                                            actions.push(crate::mouse::PanelInput::Click(
                                                crate::mouse::Click {
                                                    row: *row,
                                                    col: *col,
                                                },
                                            ));
                                            needs_redraw = true;
                                        }
                                    }
                                    crate::mouse::Key::Char(ch)
                                        if matches!(ch, 'n' | 't' | 'f' | 'r') =>
                                    {
                                        let action = match ch {
                                            'n' => ToolbarAction::NewSession,
                                            't' => ToolbarAction::ViewTerminal,
                                            'f' => ToolbarAction::ViewFiles,
                                            _ => ToolbarAction::Refresh,
                                        };
                                        if let Some(click) = click_for_target(
                                            &frame,
                                            &PanelTarget::Toolbar { action },
                                        ) {
                                            actions.push(crate::mouse::PanelInput::Click(click));
                                            needs_redraw = true;
                                        }
                                    }
                                    crate::mouse::Key::Char(ch) if view == PanelView::Plugins => {
                                        if let Some(selection) = dispatch_plugin_key_for_selection(
                                            &model.plugin_views,
                                            selected.as_ref(),
                                            ch,
                                            &view_worker,
                                            &plugin_action_worker,
                                            &mut menu_dialog,
                                            &native_menu_worker,
                                            &mut action_notice,
                                            &mut plugin_inflight,
                                        ) {
                                            selected = selection;
                                            needs_redraw = true;
                                        }
                                    }
                                    _ => {}
                                }
                            }
                            crate::mouse::PanelInput::RightClick(click) => {
                                mouse_at = Some(click);
                                if !help_open && view == PanelView::Terminal {
                                    let job =
                                        hit_at(&frame, click.row, click.col).and_then(|target| {
                                            project_menu_job_for_target(target, &model, registry)
                                        });
                                    if let Some(job) = job {
                                        submit_native_menu(
                                            &mut menu_dialog,
                                            &native_menu_worker,
                                            &mut action_notice,
                                            job,
                                        );
                                        selected = None;
                                        needs_redraw = true;
                                    }
                                } else if !help_open && view == PanelView::Git {
                                    let job = menu_target_at(&frame, click.row, click.col)
                                        .and_then(|target| {
                                            worktree_menu_job_for_target(target, &model)
                                                .or_else(|| {
                                                    branch_menu_job_for_target(target, &model)
                                                })
                                                .or_else(|| {
                                                    stash_menu_job_for_target(target, &model)
                                                })
                                                .or_else(|| tag_menu_job_for_target(target, &model))
                                                .or_else(|| {
                                                    submodule_menu_job_for_target(target, &model)
                                                })
                                        });
                                    if let Some(job) = job {
                                        submit_native_menu(
                                            &mut menu_dialog,
                                            &native_menu_worker,
                                            &mut action_notice,
                                            job,
                                        );
                                        selected = None;
                                        needs_redraw = true;
                                    }
                                } else if !help_open && view == PanelView::Plugins {
                                    let job =
                                        hit_at(&frame, click.row, click.col).and_then(|target| {
                                            plugin_row_menu_job_for_target(target, &model).or_else(
                                                || {
                                                    plugin_settings_job_for_target(
                                                        target,
                                                        &data_dir.join("database.sqlite"),
                                                    )
                                                },
                                            )
                                        });
                                    if let Some(job) = job {
                                        submit_native_menu(
                                            &mut menu_dialog,
                                            &native_menu_worker,
                                            &mut action_notice,
                                            job,
                                        );
                                        selected = None;
                                        needs_redraw = true;
                                    }
                                } else if !help_open && view == PanelView::Files {
                                    let job =
                                        hit_at(&frame, click.row, click.col).and_then(|target| {
                                            file_menu_job_for_target(target, &model)
                                        });
                                    if let Some(job) = job {
                                        submit_native_menu(
                                            &mut menu_dialog,
                                            &native_menu_worker,
                                            &mut action_notice,
                                            job,
                                        );
                                        selected = None;
                                        needs_redraw = true;
                                    }
                                }
                            }
                            crate::mouse::PanelInput::ShiftClick(click) => {
                                needs_redraw = true;
                                actions.push(crate::mouse::PanelInput::Click(click));
                            }
                            crate::mouse::PanelInput::ViewWake => {
                                // The view worker fetched with the current
                                // context; repaint only, never re-trigger a
                                // context resolve from its own wake.
                                needs_redraw = true;
                            }
                            crate::mouse::PanelInput::Wake => {
                                git_worker.trigger();
                                if plugin_context_active(view, &view_worker) {
                                    view_worker.context_changed(project_root(
                                        registry,
                                        project_ref.as_deref(),
                                    ));
                                }
                                actions.push(crate::mouse::PanelInput::Wake);
                                needs_redraw = true;
                            }
                            crate::mouse::PanelInput::StructuralWake => {
                                git_worker.trigger();
                                if plugin_context_active(view, &view_worker) {
                                    view_worker.context_changed(project_root(
                                        registry,
                                        project_ref.as_deref(),
                                    ));
                                }
                                actions.push(crate::mouse::PanelInput::Wake);
                                // The session's layout changed: the tab backfill
                                // runs on this pass instead of waiting out its
                                // fallback interval.
                                ensure_due = true;
                                needs_redraw = true;
                            }
                            other => {
                                needs_redraw = true;
                                actions.push(other);
                            }
                        }
                    }
                    for effect in ready_file_effects.drain(..) {
                        needs_redraw = true;
                        match effect {
                            FileMenuEffect::Open { rel, is_dir } => {
                                if is_dir {
                                    if !expanded.remove(&rel) {
                                        expanded.insert(rel);
                                    }
                                } else if let Some(root) = &tree_root {
                                    let _ = action_gate.submit(
                                        &action_worker,
                                        ActionJob::OpenInViewer {
                                            root: root.clone(),
                                            rel,
                                            session_id: session_id.map(str::to_string),
                                            hidden_terminal: hidden_terminal.clone(),
                                            side,
                                        },
                                    );
                                }
                            }
                            FileMenuEffect::AddIgnore {
                                repo_root,
                                path,
                                kind,
                                target,
                            } => {
                                let _ = action_gate.submit(
                                    &action_worker,
                                    ActionJob::OpenGitAddIgnore {
                                        repo: repo_root,
                                        session_id: session_id.map(str::to_string),
                                        path: path.display_lossy(),
                                        kind,
                                        target,
                                    },
                                );
                            }
                            FileMenuEffect::CopyPath { path } => {
                                let _ = action_gate.submit(
                                    &action_worker,
                                    ActionJob::CopyPath {
                                        path: path.display().to_string(),
                                    },
                                );
                            }
                        }
                    }
                    for effect in ready_worktree_effects.drain(..) {
                        needs_redraw = true;
                        match effect {
                            WorktreeMenuEffect::OpenInNewTab { path, name } => {
                                let _ = action_gate.submit(
                                    &action_worker,
                                    ActionJob::OpenWorktreeTab {
                                        path,
                                        name,
                                        session_id: session_id.map(str::to_string),
                                    },
                                );
                            }
                            WorktreeMenuEffect::Remove { repo_root, path } => {
                                let submitted = action_gate.submit(
                                    &action_worker,
                                    ActionJob::OpenGitWorktreeRemove {
                                        repo_root,
                                        path,
                                        session_id: session_id.map(str::to_string),
                                    },
                                );
                                if !submitted {
                                    action_notice = Some((
                                    "cannot open worktree remove dialog: another action is running"
                                        .to_string(),
                                    std::time::Instant::now(),
                                ));
                                }
                            }
                            WorktreeMenuEffect::CopyPath { path } => {
                                let _ = action_gate.submit(
                                    &action_worker,
                                    ActionJob::CopyPath {
                                        path: path.display().to_string(),
                                    },
                                );
                            }
                        }
                    }
                    for effect in ready_branch_effects.drain(..) {
                        needs_redraw = true;
                        match effect {
                            BranchMenuEffect::CompareWithCurrent {
                                repo_root,
                                base,
                                target,
                            } => {
                                let _ = action_gate.submit(
                                    &action_worker,
                                    ActionJob::OpenGitCompareBranches {
                                        repo: repo_root,
                                        session_id: session_id.map(str::to_string),
                                        base,
                                        target,
                                    },
                                );
                            }
                            effect => {
                                use crate::git_workspace::branch_action::BranchAction;
                                let (repo, action) = match effect {
                                    BranchMenuEffect::CompareWithCurrent { .. } => unreachable!(),
                                    BranchMenuEffect::CreateBranch {
                                        repo_root,
                                        branch,
                                        remote,
                                    } => {
                                        let source = if remote {
                                            rex_explorer_core::git::branch::BranchSource::RemoteBranch(
                                                branch,
                                            )
                                        } else {
                                            rex_explorer_core::git::branch::BranchSource::LocalBranch(
                                                branch,
                                            )
                                        };
                                        (repo_root, BranchAction::Create { source })
                                    }
                                    BranchMenuEffect::RenameBranch { repo_root, branch } => {
                                        (repo_root, BranchAction::Rename { branch })
                                    }
                                    BranchMenuEffect::DeleteBranch { repo_root, branch } => {
                                        (repo_root, BranchAction::Delete { branch })
                                    }
                                    BranchMenuEffect::SetUpstream { repo_root, branch } => {
                                        (repo_root, BranchAction::SetUpstream { branch })
                                    }
                                    BranchMenuEffect::MergeIntoCurrent { repo_root, branch } => {
                                        (repo_root, BranchAction::Merge { branch })
                                    }
                                    BranchMenuEffect::RebaseOnto { repo_root, onto } => {
                                        (repo_root, BranchAction::Rebase { onto })
                                    }
                                };
                                let _ = action_gate.submit(
                                    &action_worker,
                                    ActionJob::OpenGitBranchAction {
                                        repo,
                                        session_id: session_id.map(str::to_string),
                                        action,
                                    },
                                );
                            }
                        }
                    }
                    for effect in ready_stash_effects.drain(..) {
                        needs_redraw = true;
                        match effect {
                            StashMenuEffect::Action {
                                repo_root,
                                index,
                                sha,
                                action,
                            } => {
                                let _ = action_gate.submit(
                                    &action_worker,
                                    ActionJob::OpenGitStashAction {
                                        repo: repo_root,
                                        session_id: session_id.map(str::to_string),
                                        index,
                                        sha,
                                        action,
                                    },
                                );
                            }
                        }
                    }
                    for effect in ready_submodule_effects.drain(..) {
                        needs_redraw = true;
                        match effect {
                            SubmoduleMenuEffect::OpenInWorkspace { path } => {
                                let _ = action_gate.submit(
                                    &action_worker,
                                    ActionJob::OpenGitWorktree {
                                        repo: path,
                                        session_id: session_id.map(str::to_string),
                                    },
                                );
                            }
                            SubmoduleMenuEffect::OpenInNewTab { path, name } => {
                                let _ = action_gate.submit(
                                    &action_worker,
                                    ActionJob::OpenWorktreeTab {
                                        path,
                                        name,
                                        session_id: session_id.map(str::to_string),
                                    },
                                );
                            }
                            SubmoduleMenuEffect::CopyPath { path } => {
                                let _ = action_gate.submit(
                                    &action_worker,
                                    ActionJob::CopyPath {
                                        path: path.display().to_string(),
                                    },
                                );
                            }
                        }
                    }
                    for effect in ready_tag_effects.drain(..) {
                        needs_redraw = true;
                        match effect {
                            TagMenuEffect::OpenCommit { repo_root, oid } => {
                                let _ = action_gate.submit(
                                    &action_worker,
                                    ActionJob::OpenGitCommit {
                                        repo: repo_root,
                                        session_id: session_id.map(str::to_string),
                                        oid,
                                    },
                                );
                            }
                            TagMenuEffect::Action {
                                repo_root,
                                name,
                                oid,
                                action,
                            } => {
                                let _ = action_gate.submit(
                                    &action_worker,
                                    ActionJob::OpenGitTagAction {
                                        repo: repo_root,
                                        session_id: session_id.map(str::to_string),
                                        name,
                                        oid,
                                        action,
                                    },
                                );
                            }
                        }
                    }
                    for effect in ready_project_effects.drain(..) {
                        needs_redraw = true;
                        match effect {
                            ProjectMenuEffect::Open(project) => {
                                remember_project_selection(
                                    &project,
                                    data_dir,
                                    session_id,
                                    &mut explicit_ref,
                                );
                                let _ = action_gate.submit(
                                    &action_worker,
                                    ActionJob::SelectProject {
                                        project,
                                        session_id: session_id.map(str::to_string),
                                    },
                                );
                            }
                            ProjectMenuEffect::OpenFiles(project) => {
                                remember_project_selection(
                                    &project,
                                    data_dir,
                                    session_id,
                                    &mut explicit_ref,
                                );
                                view = PanelView::Files;
                                shown = None;
                                expanded.clear();
                            }
                            ProjectMenuEffect::ToggleFavorite(_) => {
                                // Registry write already happened on the dialog
                                // thread; the next model build shows the result.
                            }
                            ProjectMenuEffect::Rename { project, to } => {
                                // Registry rename already happened on the dialog
                                // thread; update the panel's local selection state.
                                let selected_name = explicit_ref
                                    .clone()
                                    .or_else(|| read_selection(data_dir, session_id));
                                if selected_name.as_deref() == Some(project.as_str()) {
                                    explicit_ref = Some(to.clone());
                                    if let Some(sid) = session_id {
                                        let _ = write_selection(data_dir, sid, Some(to.as_str()));
                                    }
                                }
                                if let Some(open) = project_open.remove(&project) {
                                    project_open.insert(to, open);
                                }
                            }
                            ProjectMenuEffect::Remove(project) => {
                                // Registry removal already happened on the dialog
                                // thread; clear local selection/expansion state.
                                let selected_name = explicit_ref
                                    .clone()
                                    .or_else(|| read_selection(data_dir, session_id));
                                if selected_name.as_deref() == Some(project.as_str()) {
                                    explicit_ref = None;
                                    if let Some(sid) = session_id {
                                        let _ = write_selection(data_dir, sid, None);
                                    }
                                }
                                project_open.remove(&project);
                            }
                        }
                    }
                    for plugin_id in ready_plugin_settings.drain(..) {
                        needs_redraw = true;
                        let _ = plugin_id;
                        view_worker.reload_catalog();
                        plugin_action_worker.reload_catalog();
                        view_worker.refresh_now();
                    }
                    for effect in ready_plugin_actions.drain(..) {
                        needs_redraw = true;
                        match effect {
                            ReadyPluginAction::Chosen {
                                plugin_id,
                                view_id,
                                row_id,
                                action,
                            } => {
                                match plugin_ready_action(
                                    &model.plugin_views,
                                    &plugin_id,
                                    &view_id,
                                    action,
                                ) {
                                    Ok(action) => submit_plugin_action(
                                        &plugin_id,
                                        &view_id,
                                        row_id.as_deref(),
                                        &action,
                                        &view_worker,
                                        &plugin_action_worker,
                                        &mut menu_dialog,
                                        &native_menu_worker,
                                        &mut action_notice,
                                        &mut plugin_inflight,
                                    ),
                                    Err(notice) => {
                                        action_notice =
                                            Some((notice.to_string(), std::time::Instant::now()));
                                    }
                                }
                            }
                            ReadyPluginAction::Run {
                                plugin_id,
                                view_id,
                                row_id,
                                input_value,
                                choice_id,
                                action,
                            } => match plugin_ready_action(
                                &model.plugin_views,
                                &plugin_id,
                                &view_id,
                                action,
                            ) {
                                Ok(action) => dispatch_plugin_action(
                                    &plugin_id,
                                    &view_id,
                                    row_id.as_deref(),
                                    &action.id,
                                    input_value,
                                    choice_id,
                                    &view_worker,
                                    &plugin_action_worker,
                                    &mut action_notice,
                                    &mut plugin_inflight,
                                ),
                                Err(notice) => {
                                    action_notice =
                                        Some((notice.to_string(), std::time::Instant::now()));
                                }
                            },
                        }
                    }
                    for input in actions {
                        let crate::mouse::PanelInput::Click(click) = input else {
                            if let crate::mouse::PanelInput::Scroll(direction) = input
                                && matches!(
                                    view,
                                    PanelView::Terminal
                                        | PanelView::Files
                                        | PanelView::Git
                                        | PanelView::Plugins
                                )
                            {
                                match direction {
                                    crate::mouse::Scroll::Up => {
                                        scroll.adjust(view, -(PANEL_SCROLL_STEP as isize));
                                    }
                                    crate::mouse::Scroll::Down => {
                                        scroll.adjust(view, PANEL_SCROLL_STEP as isize);
                                    }
                                }
                            }
                            continue;
                        };
                        // The click is a frame line; `--debug-clicks` reports
                        // what it landed on, which is the only way to diagnose a
                        // mapping problem from outside the pane.
                        if let Some(path) = std::env::var_os("REX_EXPLORER_DEBUG_CLICKS") {
                            use std::io::Write as _;
                            if let Ok(mut log) = std::fs::OpenOptions::new()
                                .create(true)
                                .append(true)
                                .open(&path)
                            {
                                let _ = writeln!(
                                    log,
                                    "click row={} col={} hit={:?}",
                                    click.row,
                                    click.col,
                                    hit_at(&frame, click.row, click.col)
                                );
                            }
                        }
                        if help_open {
                            help_open = false;
                            needs_redraw = true;
                            continue;
                        }
                        let hit = hit_at(&frame, click.row, click.col).cloned();
                        let navigation = is_debounced_navigation(hit.as_ref());
                        if navigation && !action_gate.can_navigate(std::time::Instant::now()) {
                            // A double-click, or a click already queued while the
                            // previous Rex call ran, must not switch/resume again.
                            continue;
                        }
                        if hit.is_some() {
                            selected = hit.clone();
                        }
                        match hit.as_ref() {
                            Some(PanelTarget::Fold { session_id }) => {
                                if !collapsed.remove(session_id) {
                                    collapsed.insert(session_id.clone());
                                }
                            }
                            Some(PanelTarget::FoldAgent { block_id }) => {
                                let key = format!("agent:{block_id}");
                                if !collapsed.remove(&key) {
                                    collapsed.insert(key);
                                }
                            }
                            Some(PanelTarget::MoreHistory) => {
                                // The reserved `history` fold key marks the
                                // HISTORY preview expanded; the fold set is the
                                // storage of this memory-only toggle.
                                if !collapsed.remove("history") {
                                    collapsed.insert("history".to_string());
                                }
                            }
                            Some(PanelTarget::FoldPlugins) => {
                                if !collapsed.remove("plugins:installed") {
                                    collapsed.insert("plugins:installed".to_string());
                                }
                            }
                            Some(PanelTarget::FoldGit { section }) => {
                                if section == "worktrees" {
                                    match &model.git {
                                        GitHeader::Repository(info) => {
                                            toggle_worktrees_folded(
                                                &info.worktrees,
                                                &mut collapsed,
                                            );
                                        }
                                        GitHeader::NotRepository => {}
                                    }
                                } else {
                                    let key = format!("git:{section}");
                                    if !collapsed.remove(&key) {
                                        collapsed.insert(key);
                                    }
                                }
                            }
                            Some(PanelTarget::MoreGit { section }) => {
                                let key = format!("git:{section}:all");
                                if !collapsed.remove(&key) {
                                    collapsed.insert(key);
                                }
                            }
                            Some(PanelTarget::SelectSession { session_id }) => {
                                let _ = action_gate.submit(
                                    &action_worker,
                                    ActionJob::SelectSession {
                                        session_id: session_id.clone(),
                                    },
                                );
                            }
                            Some(PanelTarget::OpenHistory { agent, id, cwd }) => {
                                let _ = action_gate.submit(
                                    &action_worker,
                                    ActionJob::OpenHistory {
                                        agent: agent.clone(),
                                        id: id.clone(),
                                        cwd: cwd.clone(),
                                        session_id: session_id.map(str::to_string),
                                    },
                                );
                            }
                            Some(PanelTarget::ToggleProject { name }) => {
                                let current = project_open.get(name).copied().unwrap_or(
                                    model.selected_name.as_deref() == Some(name.as_str()),
                                );
                                project_open.insert(name.clone(), !current);
                            }
                            Some(PanelTarget::SelectProject { name }) => {
                                remember_project_selection(
                                    name,
                                    data_dir,
                                    session_id,
                                    &mut explicit_ref,
                                );
                                let _ = action_gate.submit(
                                    &action_worker,
                                    ActionJob::SelectProject {
                                        project: name.clone(),
                                        session_id: session_id.map(str::to_string),
                                    },
                                );
                            }
                            Some(PanelTarget::OpenRepo { project, repo }) => {
                                remember_project_selection(
                                    project,
                                    data_dir,
                                    session_id,
                                    &mut explicit_ref,
                                );
                                let _ = action_gate.submit(
                                    &action_worker,
                                    ActionJob::OpenRepo {
                                        project: project.clone(),
                                        repo: repo.clone(),
                                        session_id: session_id.map(str::to_string),
                                    },
                                );
                            }
                            Some(PanelTarget::FocusBlock {
                                session_id,
                                window_id,
                                block_id,
                            }) => {
                                let _ = action_gate.submit(
                                    &action_worker,
                                    ActionJob::FocusBlock {
                                        session_id: session_id.clone(),
                                        window_id: window_id.clone(),
                                        block_id: block_id.clone(),
                                    },
                                );
                            }
                            Some(PanelTarget::Switch {
                                session_id,
                                window_id,
                            }) => {
                                let _ = action_gate.submit(
                                    &action_worker,
                                    ActionJob::Switch {
                                        session_id: session_id.clone(),
                                        window_id: window_id.clone(),
                                    },
                                );
                            }
                            Some(PanelTarget::Toolbar { action }) => match action {
                                // The two view icons are the panel's own: they
                                // change what the content area draws and nothing
                                // outside this process needs to know. Both drop
                                // the shown file: the folder icon always lands
                                // on the tree (a file left open from before is
                                // not what "show the files" means), and the
                                // terminal icon leaves the file view clean.
                                ToolbarAction::ViewTerminal => {
                                    view = PanelView::Terminal;
                                    shown = None;
                                    // Content area follows the sidebar, VS Code
                                    // style: the terminal icon closes the viewer
                                    // and brings the terminal back full-size.
                                    let _ = action_gate.submit(
                                        &action_worker,
                                        ActionJob::RestoreTerminal {
                                            session_id: session_id.map(str::to_string),
                                            hidden_terminal: hidden_terminal.clone(),
                                            side,
                                        },
                                    );
                                }
                                ToolbarAction::ViewFiles => {
                                    view = PanelView::Files;
                                    shown = None;
                                }
                                ToolbarAction::ViewGit => {
                                    view = PanelView::Git;
                                    shown = None;
                                }
                                ToolbarAction::ViewPlugins => {
                                    view = PanelView::Plugins;
                                    shown = None;
                                    view_worker.reload_catalog();
                                    plugin_action_worker.reload_catalog();
                                }
                                ToolbarAction::Refresh => {
                                    if let Some(root) = &dir_size_root {
                                        dir_size_worker.invalidate(root.clone());
                                    }
                                    if view == PanelView::Plugins {
                                        // `r` is a refetch only: no catalog
                                        // rebuild, no context resolve.
                                        view_worker.refresh_now();
                                    }
                                }
                                other => {
                                    let _ = action_gate.submit(
                                        &action_worker,
                                        ActionJob::Toolbar {
                                            action: *other,
                                            session_id: session_id.map(str::to_string),
                                        },
                                    );
                                    // A failed action must not kill the panel.
                                    // The toggle only detaches the block; the
                                    // process keeps running so `explorer_panel` can
                                    // show the same pane again. Drawing into a
                                    // detached pane is harmless (the output is
                                    // simply not visible), so there is nothing to
                                    // stop for.
                                }
                            },
                            Some(PanelTarget::PluginView { plugin_id, view_id }) => {
                                if let Some(index) =
                                    model.plugin_views.views.iter().position(|installed| {
                                        installed.plugin_id == *plugin_id
                                            && installed.declaration.id == *view_id
                                    })
                                {
                                    plugin_view_index = Some(index);
                                    needs_redraw = true;
                                }
                            }
                            Some(PanelTarget::PluginToolbar {
                                plugin_id,
                                view_id,
                                action_id,
                            }) => {
                                if let Some(action) =
                                    plugin_toolbar_action(&model.plugin_views, action_id).cloned()
                                {
                                    submit_plugin_action(
                                        plugin_id,
                                        view_id,
                                        None,
                                        &action,
                                        &view_worker,
                                        &plugin_action_worker,
                                        &mut menu_dialog,
                                        &native_menu_worker,
                                        &mut action_notice,
                                        &mut plugin_inflight,
                                    );
                                }
                            }
                            Some(PanelTarget::PluginRow {
                                plugin_id,
                                view_id,
                                row_id,
                            }) => {
                                let action = plugin_row(&model.plugin_views, row_id)
                                    .and_then(|row| row.actions.first())
                                    .cloned();
                                if let Some(action) = action {
                                    submit_plugin_action(
                                        plugin_id,
                                        view_id,
                                        Some(row_id),
                                        &action,
                                        &view_worker,
                                        &plugin_action_worker,
                                        &mut menu_dialog,
                                        &native_menu_worker,
                                        &mut action_notice,
                                        &mut plugin_inflight,
                                    );
                                }
                            }
                            Some(PanelTarget::PluginAction {
                                plugin_id,
                                view_id,
                                row_id,
                                action_id,
                            }) => {
                                let action = match row_id {
                                    Some(row_id) => {
                                        plugin_row_action(&model.plugin_views, row_id, action_id)
                                            .cloned()
                                    }
                                    None => plugin_toolbar_action(&model.plugin_views, action_id)
                                        .cloned(),
                                };
                                if let Some(action) = action {
                                    submit_plugin_action(
                                        plugin_id,
                                        view_id,
                                        row_id.as_deref(),
                                        &action,
                                        &view_worker,
                                        &plugin_action_worker,
                                        &mut menu_dialog,
                                        &native_menu_worker,
                                        &mut action_notice,
                                        &mut plugin_inflight,
                                    );
                                }
                            }
                            Some(PanelTarget::PluginToggle { plugin_id }) => {
                                let job = NativeMenuJob::PluginToggle {
                                    plugin_id: plugin_id.clone(),
                                    db_path: data_dir.join("database.sqlite"),
                                };
                                submit_native_menu(
                                    &mut menu_dialog,
                                    &native_menu_worker,
                                    &mut action_notice,
                                    job,
                                );
                                needs_redraw = true;
                            }
                            Some(PanelTarget::PluginEnvApprove { plugin_id }) => {
                                let job = NativeMenuJob::PluginEnvApprove {
                                    plugin_id: plugin_id.clone(),
                                    db_path: data_dir.join("database.sqlite"),
                                };
                                submit_native_menu(
                                    &mut menu_dialog,
                                    &native_menu_worker,
                                    &mut action_notice,
                                    job,
                                );
                                needs_redraw = true;
                            }
                            Some(PanelTarget::File { rel, is_dir }) => {
                                if *is_dir {
                                    // A directory folds; the tree is rebuilt from
                                    // the expanded set on the next pass, and the
                                    // clicked row is anchored to its screen row so
                                    // expanding never pushes it out of view.
                                    files_anchor = Some((rel.clone(), click.row));
                                    if !expanded.remove(rel) {
                                        expanded.insert(rel.clone());
                                    }
                                } else if let Some(root) = &tree_root {
                                    // The file opens in the whole content area
                                    // (the terminal is hidden meanwhile); the
                                    // inline sidebar view is only the fallback
                                    // when Rex cannot be asked.
                                    let _ = action_gate.submit(
                                        &action_worker,
                                        ActionJob::OpenInViewer {
                                            root: root.clone(),
                                            rel: rel.clone(),
                                            session_id: session_id.map(str::to_string),
                                            hidden_terminal: hidden_terminal.clone(),
                                            side,
                                        },
                                    );
                                }
                            }
                            Some(PanelTarget::OpenGit { repo }) => {
                                let _ = action_gate.submit(
                                    &action_worker,
                                    ActionJob::OpenGitWorkspace {
                                        repo: repo.clone(),
                                        session_id: session_id.map(str::to_string),
                                        file: None,
                                        side: None,
                                    },
                                );
                            }
                            Some(PanelTarget::OpenGitFile { repo, path, side }) => {
                                let _ = action_gate.submit(
                                    &action_worker,
                                    ActionJob::OpenGitWorkspace {
                                        repo: repo.clone(),
                                        session_id: session_id.map(str::to_string),
                                        file: Some(path.clone()),
                                        side: Some(side.as_str().to_string()),
                                    },
                                );
                            }
                            Some(PanelTarget::OpenGitCommit { repo, oid }) => {
                                let _ = action_gate.submit(
                                    &action_worker,
                                    ActionJob::OpenGitCommit {
                                        repo: repo.clone(),
                                        session_id: session_id.map(str::to_string),
                                        oid: oid.clone(),
                                    },
                                );
                            }
                            Some(PanelTarget::BranchMenu { repo, oid, .. }) => {
                                let _ = action_gate.submit(
                                    &action_worker,
                                    ActionJob::OpenGitCommit {
                                        repo: repo.clone(),
                                        session_id: session_id.map(str::to_string),
                                        oid: oid.clone(),
                                    },
                                );
                            }
                            Some(PanelTarget::OpenGitCheckoutBranch { repo, branch, oid }) => {
                                let _ = action_gate.submit(
                                    &action_worker,
                                    ActionJob::OpenGitCheckoutBranch {
                                        repo: repo.clone(),
                                        session_id: session_id.map(str::to_string),
                                        branch: branch.clone(),
                                        oid: oid.clone(),
                                    },
                                );
                            }
                            Some(PanelTarget::OpenGitGraph { repo }) => {
                                let _ = action_gate.submit(
                                    &action_worker,
                                    ActionJob::OpenGitGraph {
                                        repo: repo.clone(),
                                        session_id: session_id.map(str::to_string),
                                    },
                                );
                            }
                            Some(PanelTarget::OpenGitSync { repo, action }) => {
                                let _ = action_gate.submit(
                                    &action_worker,
                                    ActionJob::OpenGitSync {
                                        repo: repo.clone(),
                                        session_id: session_id.map(str::to_string),
                                        action: *action,
                                    },
                                );
                            }
                            Some(PanelTarget::OpenGitStash { repo, index, sha }) => {
                                let _ = action_gate.submit(
                                    &action_worker,
                                    ActionJob::OpenGitStash {
                                        repo: repo.clone(),
                                        session_id: session_id.map(str::to_string),
                                        index: *index,
                                        sha: sha.clone(),
                                    },
                                );
                            }
                            Some(PanelTarget::StashMenu { .. }) => {}
                            Some(PanelTarget::TagMenu { .. }) => {}
                            Some(PanelTarget::OpenGitWorktree { repo }) => {
                                let _ = action_gate.submit(
                                    &action_worker,
                                    ActionJob::OpenGitWorktree {
                                        repo: repo.clone(),
                                        session_id: session_id.map(str::to_string),
                                    },
                                );
                            }
                            Some(PanelTarget::OpenGitSubmodule { repo }) => {
                                let _ = action_gate.submit(
                                    &action_worker,
                                    ActionJob::OpenGitWorktree {
                                        repo: repo.clone(),
                                        session_id: session_id.map(str::to_string),
                                    },
                                );
                            }
                            Some(PanelTarget::SubmoduleMenu { .. }) => {}
                            Some(PanelTarget::OpenGitWorktrees { repo }) => {
                                let _ = action_gate.submit(
                                    &action_worker,
                                    ActionJob::OpenGitWorktrees {
                                        repo: repo.clone(),
                                        session_id: session_id.map(str::to_string),
                                    },
                                );
                            }
                            Some(PanelTarget::OpenGitNewWorktree { repo }) => {
                                let _ = action_gate.submit(
                                    &action_worker,
                                    ActionJob::OpenGitNewWorktree {
                                        repo: repo.clone(),
                                        session_id: session_id.map(str::to_string),
                                    },
                                );
                            }
                            Some(PanelTarget::FileBack) => shown = None,
                            // A click on a row with no target, or one a wrapped
                            // line shifted, is a no-op by design.
                            None => {}
                        }
                    }
                    // Keep the keyboard selection only while its row is still
                    // on screen; a fold, view change or scroll can remove it.
                    let entries_after = selectable_entries(&frame);
                    if let Some(target) = &selected
                        && !entries_after
                            .iter()
                            .any(|(_, _, row_target)| row_target == target)
                    {
                        selected = None;
                    }
                    if let Some(target) = &selected
                        && let Some((row, _, _)) = entries_after
                            .iter()
                            .find(|(_, _, row_target)| row_target == target)
                    {
                        mark_selected_row(&mut frame, *row, colorize, git_palette.theme());
                    }
                    last_hits = frame.hits.clone();
                    crate::render::begin_synchronized(&mut out, synchronized)?;
                    let theme = git_palette.theme();
                    if kitty_logos && kitty_upload.should_upload(pane_size, theme) {
                        out.write_all(crate::kitty::upload_commands(theme).as_bytes())?;
                    }
                    match paint_plan(prev_lines, 0, rule_width) {
                        PaintPlan::Fresh => {
                            // No trailing newline: a full-height pane frame must
                            // not scroll the terminal when painted at home.
                            write!(out, "{}", frame.text)?;
                            prev_lines = frame.text.lines().count();
                        }
                        PaintPlan::HomeRedraw => {
                            prev_lines = home_rewrite_frame(&mut out, &frame.text)?;
                        }
                    }
                    crate::render::end_synchronized(&mut out, synchronized)?;
                    // The hand pointer follows the frame under the last known
                    // pointer cell; it is one small OSC write, not a repaint.
                    let desired_pointer = match mouse_at {
                        Some(click) if hit_at(&frame, click.row, click.col).is_some() => "pointer",
                        _ => "default",
                    };
                    if desired_pointer != pointer_shape {
                        write!(out, "\x1b]22;{desired_pointer}\x1b\\")?;
                        out.flush()?;
                        pointer_shape = desired_pointer;
                    }
                    if needs_redraw {
                        // A click, key or wake should land immediately, not up
                        // to `secs` later; rebuild against the fresh state now.
                        continue;
                    }
                    let hover_hit_row = mouse_at.and_then(|click| hit_row_at(&last_hits, click));
                    // The wait between ticks *is* the channel: input wakes it at
                    // once. A follower polls the leader's cache file (and the
                    // leader lock, to take over if the leader exits) every
                    // quarter second, so only one panel asks Rex for sessions.
                    let tick = std::time::Duration::from_secs(secs);
                    let started = std::time::Instant::now();
                    loop {
                        let elapsed = started.elapsed();
                        if elapsed >= tick {
                            break;
                        }
                        let step = (tick - elapsed).min(std::time::Duration::from_millis(250));
                        match crate::appearance::recv_with_timeout(
                            &input_rx,
                            step,
                            &mut appearance_probe,
                        ) {
                            Ok(crate::mouse::PanelInput::Hover(click))
                            | Ok(crate::mouse::PanelInput::Drag(click)) => {
                                let update =
                                    hover_update(&last_hits, click, pointer_shape, hover_hit_row);
                                mouse_at = Some(click);
                                if update.pointer_changed {
                                    write!(out, "\x1b]22;{}\x1b\\", update.pointer_shape)?;
                                    out.flush()?;
                                    pointer_shape = update.pointer_shape;
                                }
                                if update.redraw {
                                    break;
                                }
                            }
                            Ok(input) => {
                                carried.push(input);
                                break;
                            }
                            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                                if session_refresh.poll(session_id, data_dir) {
                                    carried.push(crate::mouse::PanelInput::Wake);
                                    break;
                                }
                            }
                            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                                std::thread::sleep(step);
                            }
                        }
                    }
                }
                #[allow(unreachable_code)]
                {
                    stop.store(true, std::sync::atomic::Ordering::Relaxed);
                    drop(mouse);
                }
                Ok(())
            })?;
        }
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;

    fn tail_hit(row: usize) -> HitRow {
        HitRow::whole_row(
            row,
            PanelTarget::MoreGit {
                section: "branches".into(),
            },
        )
    }

    #[test]
    fn hover_redraws_only_when_the_hit_row_changes() {
        let hits = vec![tail_hit(5), tail_hit(8)];
        let click = |row, col| crate::mouse::Click { row, col };
        let mut pointer = "default";
        let mut hover_row = None;

        // Enter a hit row: one redraw and the hand pointer.
        let update = hover_update(&hits, click(5, 0), pointer, hover_row);
        assert!(update.redraw, "enter triggers a redraw");
        assert!(update.pointer_changed);
        assert_eq!(update.pointer_shape, "pointer");
        pointer = update.pointer_shape;
        hover_row = Some(5);

        // Motion within the same row: no redraw and no pointer change.
        let update = hover_update(&hits, click(5, 12), pointer, hover_row);
        assert!(!update.redraw, "motion within a row does not redraw");
        assert!(!update.pointer_changed);
        assert_eq!(update.pointer_shape, "pointer");

        // Move to another hit row: one redraw, the pointer stays a hand.
        let update = hover_update(&hits, click(8, 0), pointer, hover_row);
        assert!(update.redraw, "changing hit row triggers a redraw");
        assert!(!update.pointer_changed);
        hover_row = Some(8);

        // Leave to a row with no hit: one redraw and the default pointer.
        let update = hover_update(&hits, click(2, 0), pointer, hover_row);
        assert!(update.redraw, "leave triggers a redraw");
        assert!(update.pointer_changed);
        assert_eq!(update.pointer_shape, "default");
        pointer = update.pointer_shape;
        hover_row = None;

        // Motion with no hit row: no redraw.
        let update = hover_update(&hits, click(2, 1), pointer, hover_row);
        assert!(!update.redraw, "motion outside hit rows does not redraw");
        assert!(!update.pointer_changed);
    }
}
