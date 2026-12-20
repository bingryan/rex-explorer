//! The interactive Git workspace pane (`rex-explorer git-workspace`).
//!
//! Phase 2 shell: state, placeholder views, rendering, input, layer
//! self-management, and the sidebar control socket.

use std::io::{IsTerminal, Write};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use rex_explorer_core::git::repo::{Oid, RepoPath, discover};

pub mod input;
pub mod layer;
pub mod open;
pub mod ops;
pub mod render;
pub mod socket;
pub mod state;

use state::{ChangesFilter, GitWorkspaceState, Side, ViewState};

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
    Graph,
    Commit,
}

fn initial_view(view: OpenView, sha: Option<&str>, file: Option<&str>) -> Result<ViewState> {
    match view {
        OpenView::Changes => {
            let selected = match file {
                Some(path) => Some((Side::Unstaged, RepoPath::new(path)?)),
                None => None,
            };
            Ok(ViewState::Changes {
                filter: ChangesFilter::All,
                selected,
                scroll: 0,
            })
        }
        OpenView::Graph => Ok(ViewState::Graph {
            selected: sha.map(Oid::new).transpose()?,
            top: 0,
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
    }
}

fn view_for_target(target: socket::NavigateTarget) -> ViewState {
    match target {
        socket::NavigateTarget::Changes { file, side } => ViewState::Changes {
            filter: ChangesFilter::All,
            selected: file.map(|path| (side, path)),
            scroll: 0,
        },
        socket::NavigateTarget::Graph { selected } => ViewState::Graph { selected, top: 0 },
        socket::NavigateTarget::Commit { id } => ViewState::Commit {
            id,
            selected_file: None,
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

fn paint(out: &mut impl Write, state: &GitWorkspaceState, sync: bool) -> std::io::Result<()> {
    let (rows, cols) = crate::viewer::terminal_size().unwrap_or((24, 80));
    let frame = render::render_frame(state, cols, rows, true);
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
        let _ = rex.resize_layer(&session, &layer_id, bounds);
        let _ = tx.send(layer::LayerEvent::ResizeFinished);
    });
}

/// Entry point for `rex-explorer git-workspace`.
pub fn run(
    session: String,
    repo: &Path,
    view: OpenView,
    sha: Option<&str>,
    file: Option<&str>,
) -> Result<()> {
    if session.trim().is_empty() {
        bail!("git-workspace requires --session");
    }
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        bail!("git-workspace requires a tty");
    }
    let repo_ctx = discover(repo).context("discovering the repository")?;
    let initial = initial_view(view, sha, file)?;
    let mut state = GitWorkspaceState::with_view(repo_ctx, initial);

    let rex: Arc<dyn layer::RexLayer> = Arc::new(layer::SystemRexLayer::new());
    let bounds_file = layer::bounds_path(&crate::data_dir());
    let saved = layer::load_bounds(&bounds_file).unwrap_or(layer::DEFAULT_BOUNDS);
    let mut layers = layer::LayerController::new(saved);
    let own_block = std::env::var("REX_BLOCK")
        .ok()
        .map(|b| b.trim().to_string())
        .filter(|b| !b.is_empty());
    let _runtime_files = RuntimeFilesGuard::new(own_block.as_deref());
    state.block_id = own_block.clone();
    let (layer_tx, layer_rx) = std::sync::mpsc::channel::<layer::LayerEvent>();
    let _event_stream = match own_block.as_deref() {
        Some(block) => {
            if let Ok(view) = rex.session_view(&session)
                && let Some(own) = layer::find_own_layer(&view, block)
            {
                state.window_id = Some(own.window_id.clone());
                layers.set_initial_layer(own);
            }
            rex.spawn_events(&session, block, layer_tx.clone())
        }
        None => None,
    };

    let worker = layer::LayerWorker::spawn(Arc::clone(&rex), session.clone());
    let writer = ops::GitWriter::spawn();
    let (_dialog_tx, dialog_rx) = std::sync::mpsc::channel::<ops::DialogOutcome>();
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
    crate::mouse::spawn_input_reader(stop.clone(), input_tx);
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
    sync_state(own_block.as_deref(), &state);
    paint(&mut out, &state, sync)?;

    'serve: loop {
        if TERMINATE.load(Ordering::Relaxed) {
            break 'serve;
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
                Ok(layer::LayerEvent::ResizeFinished) => {
                    if let Some(bounds) = layers.finish_resize()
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
                        paint(&mut out, &state, sync)?;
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
            ops::finish_dialog(&mut state, outcome, &writer, Instant::now());
            sync_state(own_block.as_deref(), &state);
            paint(&mut out, &state, sync)?;
        }
        while let Some(completion) = writer.try_recv() {
            ops::finish_write(&mut state, completion, Instant::now());
            sync_state(own_block.as_deref(), &state);
            paint(&mut out, &state, sync)?;
        }
        state.op.expire_notice(Instant::now());
        while let Ok(message) = control_rx.try_recv() {
            let result: std::result::Result<(), String> = match message.request {
                socket::ControlRequest::Refresh => {
                    state.bump_generation();
                    sync_state(own_block.as_deref(), &state);
                    paint(&mut out, &state, sync).map_err(|error| error.to_string())
                }
                socket::ControlRequest::Navigate(nav) => {
                    let target_view = view_for_target(nav.target);
                    if state.repo.root == nav.repo.root {
                        state.navigate(target_view);
                    } else {
                        state.switch_repo(nav.repo);
                        state.view = target_view;
                    }
                    sync_state(own_block.as_deref(), &state);
                    paint(&mut out, &state, sync).map_err(|error| error.to_string())
                }
            };
            let _ = message.reply.send(result);
        }
        if let Some(bounds) = layers.poll_save(Instant::now()) {
            let _ = layer::save_bounds(&bounds_file, bounds);
        }
        if RESIZED.swap(false, Ordering::Relaxed) {
            paint(&mut out, &state, sync)?;
        }
        match input_rx.recv_timeout(Duration::from_millis(20)) {
            Ok(input) => {
                let intent = input::map_input(input);
                let redraw = match intent {
                    input::Intent::Quit => {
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
                    input::Intent::Click(click) => {
                        let (rows, cols) = crate::viewer::terminal_size().unwrap_or((24, 80));
                        if click.row == 1 {
                            match render::title_control_at(cols, click.col) {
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
                                    layers.drag_start(click.col, click.row, cols, rows);
                                }
                            }
                        } else if click.row == 0 {
                            layers.drag_start(click.col, click.row, cols, rows);
                        }
                        false
                    }
                    input::Intent::Drag(click) => {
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
                    input::Intent::Focus(false) | input::Intent::Release => {
                        layers.drag_cancel();
                        false
                    }
                    input::Intent::Focus(true) => false,
                    input::Intent::Back => state.back(),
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
                    // Selection, open, and write actions arrive with the
                    // Changes/Graph phases.
                    _ => false,
                };
                if redraw {
                    sync_state(own_block.as_deref(), &state);
                    paint(&mut out, &state, sync)?;
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break 'serve,
        }
    }
    if let Some(bounds) = layers.poll_save(Instant::now() + layer::SAVE_DEBOUNCE) {
        let _ = layer::save_bounds(&bounds_file, bounds);
    }
    stop.store(true, Ordering::Relaxed);
    Ok(())
}
