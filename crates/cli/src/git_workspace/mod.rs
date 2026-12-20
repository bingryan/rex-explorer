//! The interactive Git workspace pane (`rex-explorer git-workspace`).
//!
//! Phase 2 shell: state, placeholder views, rendering, and input. Layer
//! self-management and the control socket arrive in the next commits.

use std::io::{IsTerminal, Write};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, bail};

use rex_explorer_core::git::repo::{Oid, RepoPath, discover};

pub mod input;
pub mod render;
pub mod state;

use state::{ChangesFilter, GitWorkspaceState, Side, ViewState};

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

fn paint(out: &mut impl Write, state: &GitWorkspaceState, sync: bool) -> std::io::Result<()> {
    let (rows, cols) = crate::viewer::terminal_size().unwrap_or((24, 80));
    let frame = render::render_frame(state, cols, rows, true);
    crate::render::begin_synchronized(out, sync)?;
    out.write_all(frame.as_bytes())?;
    crate::render::end_synchronized(out, sync)
}

static RESIZED: AtomicBool = AtomicBool::new(false);

extern "C" fn on_resize(_: libc::c_int) {
    RESIZED.store(true, Ordering::Relaxed);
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

    let _mouse = crate::mouse::MouseMode::enable()?;
    let stop = Arc::new(AtomicBool::new(false));
    let (input_tx, input_rx) = std::sync::mpsc::channel::<crate::mouse::PanelInput>();
    crate::mouse::spawn_input_reader(stop.clone(), input_tx);
    // SAFETY: the handler only stores to an atomic.
    unsafe {
        libc::signal(libc::SIGWINCH, on_resize as *const () as libc::sighandler_t);
    }
    RESIZED.store(false, Ordering::Relaxed);

    let mut out = std::io::stdout();
    let sync = crate::render::synchronized_output(true);
    paint(&mut out, &state, sync)?;

    loop {
        if RESIZED.swap(false, Ordering::Relaxed) {
            paint(&mut out, &state, sync)?;
        }
        match input_rx.recv_timeout(Duration::from_millis(50)) {
            Ok(input) => {
                let intent = input::map_input(input);
                let redraw = match intent {
                    input::Intent::Quit => break,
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
                    // Selection, open, write actions, and layer controls are
                    // filled in by the Changes/Graph and layer phases.
                    _ => false,
                };
                if redraw {
                    paint(&mut out, &state, sync)?;
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    stop.store(true, Ordering::Relaxed);
    Ok(())
}
