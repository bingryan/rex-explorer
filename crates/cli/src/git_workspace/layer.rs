//! Floating-layer self-management for the Git workspace pane (design §5).
//!
//! The pane finds its own layer by `$REX_BLOCK` in `session.view`, drags by
//! its title row, minimizes/maximizes/closes through the Rex API, persists
//! bounds after a 500 ms quiet period, and listens to one session event stream
//! instead of polling `session.view`.

use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

/// The block label the workspace layer carries.
pub const WORKSPACE_LABEL: &str = "rex-explorer git";
/// The panel block label used to detect the sidebar in a tiled layout.
const PANEL_LABEL: &str = "rex-explorer panel";
/// Default bounds when no preference has been saved and no sidebar is present
/// (68 % width, 84 % height, centered in the whole window).
pub const DEFAULT_BOUNDS: Bounds = [0.16, 0.06, 0.68, 0.84];
/// Maximized bounds toggled by the title-bar button; restore returns to the
/// saved bounds, or to the sidebar-aware default when none was saved.
pub const MAXIMIZED_BOUNDS: Bounds = [0.02, 0.03, 0.96, 0.94];
/// Quiet period before saving bounds.
pub const SAVE_DEBOUNCE: Duration = Duration::from_millis(500);
/// Debug-only drag trace file path (design §5.3).
pub const DRAG_TRACE_ENV: &str = "REX_EXPLORER_DRAG_TRACE";

pub type Bounds = [f64; 4];

/// Append-only drag trace, opened only when `REX_EXPLORER_DRAG_TRACE` is set.
#[derive(Debug)]
pub struct DragTrace {
    started: Instant,
    file: File,
}

impl DragTrace {
    pub fn from_env() -> Option<Self> {
        let path = std::env::var_os(DRAG_TRACE_ENV)?;
        if path.is_empty() {
            return None;
        }
        match Self::open(Path::new(&path)) {
            Ok(trace) => Some(trace),
            Err(error) => {
                eprintln!(
                    "git-workspace: cannot open drag trace {}: {error}",
                    Path::new(&path).display()
                );
                None
            }
        }
    }

    pub fn open(path: &Path) -> std::io::Result<Self> {
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .mode(0o600)
            .open(path)?;
        let metadata = file.metadata()?;
        validate_trace_file(metadata.is_file(), metadata.uid(), unsafe {
            libc::geteuid()
        })?;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        Ok(Self {
            started: Instant::now(),
            file,
        })
    }

    fn record(&mut self, fields: std::fmt::Arguments<'_>) {
        let ms = self.started.elapsed().as_millis();
        let _ = writeln!(self.file, "{ms}\t{fields}");
        let _ = self.file.flush();
    }
}

fn validate_trace_file(is_file: bool, owner_uid: u32, euid: u32) -> std::io::Result<()> {
    if !is_file {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    if owner_uid != euid {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "owned by another user",
        ));
    }
    Ok(())
}

fn fmt_bounds(bounds: Bounds) -> String {
    format!(
        "{:.6},{:.6},{:.6},{:.6}",
        bounds[0], bounds[1], bounds[2], bounds[3]
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayerState {
    Normal,
    Minimized,
}

#[derive(Debug, Clone, PartialEq)]
pub struct OwnLayer {
    pub window_id: String,
    pub layer_id: String,
    pub bounds: Bounds,
    pub state: LayerState,
}

/// Events the pane reacts to from its session-scoped event stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LayerEvent {
    SessionViewChanged,
    BlockClosed,
    ResizeFinished(Result<(), String>),
    StreamEnded,
}

pub trait LayerEventStream {}

/// One Rex call handed to the pane's layer worker thread.
#[derive(Debug, Clone)]
pub enum LayerJob {
    ReadView,
    ReadPaneSize {
        block_id: String,
    },
    Minimize {
        layer_id: String,
    },
    ToggleMaximize {
        layer_id: String,
        bounds: Bounds,
        maximized: bool,
    },
    Close {
        layer_id: String,
    },
}

/// Result of one worker job.
#[derive(Debug)]
pub enum LayerJobResult {
    View(Result<Value>),
    PaneSize(Result<(usize, usize)>),
    Minimize(Result<()>),
    ToggleMaximize {
        result: Result<()>,
        bounds: Bounds,
        maximized: bool,
    },
    Close(Result<()>),
}

/// Serializes Rex layer calls on a background thread so the render loop
/// never blocks on a Rex CLI connect.
pub struct LayerWorker {
    tx: mpsc::Sender<LayerJob>,
    rx: mpsc::Receiver<LayerJobResult>,
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl LayerWorker {
    pub fn spawn(rex: Arc<dyn RexLayer>, session: String) -> Self {
        let (tx, job_rx) = mpsc::channel::<LayerJob>();
        let (result_tx, rx) = mpsc::channel::<LayerJobResult>();
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let handle = std::thread::spawn(move || {
            while !thread_stop.load(Ordering::Relaxed) {
                let Ok(job) = job_rx.recv_timeout(Duration::from_millis(100)) else {
                    continue;
                };
                let result = match job {
                    LayerJob::ReadView => LayerJobResult::View(rex.session_view(&session)),
                    LayerJob::ReadPaneSize { block_id } => {
                        LayerJobResult::PaneSize(rex.block_size(&session, &block_id))
                    }
                    LayerJob::Minimize { layer_id } => LayerJobResult::Minimize(
                        rex.set_layer_state(&session, &layer_id, LayerState::Minimized, false),
                    ),
                    LayerJob::ToggleMaximize {
                        layer_id,
                        bounds,
                        maximized,
                    } => LayerJobResult::ToggleMaximize {
                        result: rex.resize_layer(&session, &layer_id, bounds),
                        bounds,
                        maximized,
                    },
                    LayerJob::Close { layer_id } => {
                        LayerJobResult::Close(rex.close_layer(&session, &layer_id))
                    }
                };
                if result_tx.send(result).is_err() {
                    break;
                }
            }
        });
        Self {
            tx,
            rx,
            stop,
            handle: Some(handle),
        }
    }

    pub fn submit(&self, job: LayerJob) -> bool {
        self.tx.send(job).is_ok()
    }

    pub fn try_recv(&self) -> Option<LayerJobResult> {
        self.rx.try_recv().ok()
    }

    pub fn recv_timeout(
        &self,
        timeout: Duration,
    ) -> Result<LayerJobResult, mpsc::RecvTimeoutError> {
        self.rx.recv_timeout(timeout)
    }
}

impl Drop for LayerWorker {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // Do not join: a Rex call can block; the thread exits once it returns.
        self.handle.take();
    }
}

/// Small Rex boundary so layer logic is testable with a fake.
pub trait RexLayer: Send + Sync {
    fn session_view(&self, session_id: &str) -> Result<Value>;
    /// The pane's terminal size in cells as Rex renders it.
    fn block_size(&self, session_id: &str, block_id: &str) -> Result<(usize, usize)>;
    fn resize_layer(&self, session_id: &str, layer_id: &str, bounds: Bounds) -> Result<()>;
    fn set_layer_state(
        &self,
        session_id: &str,
        layer_id: &str,
        state: LayerState,
        focus: bool,
    ) -> Result<()>;
    fn close_layer(&self, session_id: &str, layer_id: &str) -> Result<()>;
    fn spawn_events(
        &self,
        session_id: &str,
        own_block: &str,
        sink: mpsc::Sender<LayerEvent>,
    ) -> Option<Box<dyn LayerEventStream>>;
}

/// Production implementation backed by the `rex` CLI. Every call carries
/// `-s <session>`.
pub struct SystemRexLayer {
    rex_bin: String,
}

impl SystemRexLayer {
    pub fn new() -> Self {
        Self {
            rex_bin: crate::panel::resolve_rex_bin(),
        }
    }

    fn api_call(&self, session_id: &str, method: &str, args: Value) -> Result<String> {
        let out = Command::new(&self.rex_bin)
            .args(["--autostart=false", "-s", session_id, "api", "call", method])
            .arg(args.to_string())
            .output()
            .with_context(|| format!("failed to run rex `{}`", self.rex_bin))?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            bail!(
                "rex {method} failed: {}",
                if stderr.is_empty() {
                    format!("exit status {}", out.status)
                } else {
                    stderr
                }
            );
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }
}

impl Default for SystemRexLayer {
    fn default() -> Self {
        Self::new()
    }
}

impl RexLayer for SystemRexLayer {
    fn session_view(&self, session_id: &str) -> Result<Value> {
        let out = Command::new(&self.rex_bin)
            .args([
                "--autostart=false",
                "-s",
                session_id,
                "api",
                "call",
                "session.view",
            ])
            .output()
            .with_context(|| format!("failed to run rex `{}`", self.rex_bin))?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            bail!(
                "rex session.view failed: {}",
                if stderr.is_empty() {
                    format!("exit status {}", out.status)
                } else {
                    stderr
                }
            );
        }
        serde_json::from_slice(&out.stdout).context("parsing session.view JSON")
    }

    fn block_size(&self, session_id: &str, block_id: &str) -> Result<(usize, usize)> {
        let reply = self.api_call(
            session_id,
            "block.method",
            json!({
                "session_id": session_id,
                "block_id": block_id,
                "method": "size",
                "args": {},
            }),
        )?;
        let value: Value =
            serde_json::from_str(&reply).context("parsing block.method size JSON")?;
        let cols = value
            .get("columns")
            .and_then(|v| v.as_u64())
            .filter(|&n| n > 0)
            .context("block.method size returned no columns")?;
        let rows = value
            .get("rows")
            .and_then(|v| v.as_u64())
            .filter(|&n| n > 0)
            .context("block.method size returned no rows")?;
        Ok((cols as usize, rows as usize))
    }

    fn resize_layer(&self, session_id: &str, layer_id: &str, bounds: Bounds) -> Result<()> {
        self.api_call(
            session_id,
            "session.resize_layer",
            json!({
                "session_id": session_id,
                "layer_id": layer_id,
                "bounds": bounds,
            }),
        )
        .map(|_| ())
    }

    fn set_layer_state(
        &self,
        session_id: &str,
        layer_id: &str,
        state: LayerState,
        focus: bool,
    ) -> Result<()> {
        let state = match state {
            LayerState::Normal => "normal",
            LayerState::Minimized => "minimized",
        };
        let mut args = json!({
            "session_id": session_id,
            "layer_id": layer_id,
            "state": state,
        });
        if focus {
            args["focus"] = json!(true);
        }
        self.api_call(session_id, "session.set_layer_state", args)
            .map(|_| ())
    }

    fn close_layer(&self, session_id: &str, layer_id: &str) -> Result<()> {
        self.api_call(
            session_id,
            "session.close_layer",
            json!({
                "session_id": session_id,
                "layer_id": layer_id,
            }),
        )
        .map(|_| ())
    }

    fn spawn_events(
        &self,
        session_id: &str,
        own_block: &str,
        sink: mpsc::Sender<LayerEvent>,
    ) -> Option<Box<dyn LayerEventStream>> {
        let child = Command::new(&self.rex_bin)
            .args(["--autostart=false", "events", "-s", session_id, "--json"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let stream = EventStream::new(child, own_block.to_string(), sink);
        Some(Box::new(stream))
    }
}

struct EventStream {
    stop: Arc<AtomicBool>,
    child: Option<Child>,
}

impl EventStream {
    fn new(mut child: Child, own_block: String, sink: mpsc::Sender<LayerEvent>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        if let Some(stdout) = child.stdout.take() {
            std::thread::spawn(move || {
                let reader = BufReader::new(stdout);
                for line in reader.lines() {
                    if thread_stop.load(Ordering::Relaxed) {
                        break;
                    }
                    let Ok(line) = line else { break };
                    if let Some(event) = classify_event_line(&line, &own_block)
                        && sink.send(event).is_err()
                    {
                        break;
                    }
                }
                let _ = sink.send(LayerEvent::StreamEnded);
            });
        }
        Self {
            stop,
            child: Some(child),
        }
    }
}

impl LayerEventStream for EventStream {}

impl Drop for EventStream {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// Find the floating layer containing `own_block` in a `session.view` reply.
pub fn find_own_layer(view: &Value, own_block: &str) -> Option<OwnLayer> {
    for window in view.get("windows")?.as_array()? {
        let window_id = window.get("window_id")?.as_str()?.to_string();
        let Some(layers) = window.get("layers").and_then(|v| v.as_array()) else {
            continue;
        };
        for layer in layers {
            if !super::is_floating_layer(layer) {
                continue;
            }
            let contains = layer
                .get("blocks")
                .and_then(|v| v.as_array())
                .is_some_and(|blocks| {
                    blocks.iter().any(|block| {
                        block.get("block_id").and_then(|v| v.as_str()) == Some(own_block)
                    })
                });
            if !contains {
                continue;
            }
            let layer_id = layer.get("layer_id")?.as_str()?.to_string();
            let bounds = parse_bounds(layer.get("bounds")?)?;
            let state = match layer.get("state").and_then(|v| v.as_str()) {
                Some("minimized") => LayerState::Minimized,
                _ => LayerState::Normal,
            };
            return Some(OwnLayer {
                window_id,
                layer_id,
                bounds,
                state,
            });
        }
    }
    None
}

fn parse_bounds(value: &Value) -> Option<Bounds> {
    let arr = value.as_array()?;
    if arr.len() != 4 {
        return None;
    }
    let mut bounds = [0.0; 4];
    for (slot, item) in bounds.iter_mut().zip(arr) {
        let number = item.as_f64()?;
        if !number.is_finite() {
            return None;
        }
        *slot = number;
    }
    if bounds[2] <= 0.0 || bounds[3] <= 0.0 {
        return None;
    }
    Some(bounds)
}

/// Classify one `rex events -s <session> --json` line for this pane.
pub fn classify_event_line(line: &str, own_block: &str) -> Option<LayerEvent> {
    let value: Value = serde_json::from_str(line.trim()).ok()?;
    let top = value.get("type").and_then(|v| v.as_str()).unwrap_or("");
    let (kind, payload) = if top == "session_event" {
        let event = value.pointer("/payload/event")?;
        (
            event.get("type").and_then(|v| v.as_str()).unwrap_or(""),
            event.get("payload"),
        )
    } else {
        (top, value.get("payload"))
    };
    match kind {
        "session_view_changed" => Some(LayerEvent::SessionViewChanged),
        "block_closed" => {
            let block_id = payload
                .and_then(|p| p.get("block_id"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            (block_id == own_block).then_some(LayerEvent::BlockClosed)
        }
        _ => None,
    }
}

fn clamp_bounds(bounds: Bounds) -> Bounds {
    let w = bounds[2].clamp(0.01, 1.0);
    let h = bounds[3].clamp(0.01, 1.0);
    let x = bounds[0].clamp(0.0, (1.0 - w).max(0.0));
    let y = bounds[1].clamp(0.0, (1.0 - h).max(0.0));
    [x, y, w, h]
}

/// Default bounds for a new layer in `window_id`: 68 % wide and 84 % high,
/// centered in the content area beside the window's tiled sidebar, or in the
/// whole window when no sidebar is present. A sidebar wider than the 30 %
/// margin keeps the same width and clamps `x` inside the window; overlap is
/// accepted then.
pub fn default_bounds_for_window(view: &Value, window_id: &str) -> Bounds {
    let Some(window) = view
        .get("windows")
        .and_then(Value::as_array)
        .and_then(|windows| {
            windows
                .iter()
                .find(|window| window.get("window_id").and_then(Value::as_str) == Some(window_id))
        })
    else {
        return DEFAULT_BOUNDS;
    };
    let Some(sidebar) = find_sidebar_rect(window) else {
        return DEFAULT_BOUNDS;
    };
    let width = DEFAULT_BOUNDS[2];
    let sidebar_width = sidebar[2].clamp(0.0, 1.0);
    let raw_x = if sidebar[0] > 0.5 {
        (1.0 - sidebar_width - width) / 2.0
    } else {
        sidebar_width + (1.0 - sidebar_width - width) / 2.0
    };
    let x = raw_x.clamp(0.0, (1.0 - width).max(0.0));
    // Keep the published defaults clean (e.g. 0.3, not 0.30000000000000004).
    let x = (x * 1e6).round() / 1e6;
    [x, DEFAULT_BOUNDS[1], width, DEFAULT_BOUNDS[3]]
}

/// Find the sidebar panel's rect in the window's tiled layout tree.
fn find_sidebar_rect(window: &Value) -> Option<Bounds> {
    for layer in window.get("layers")?.as_array()? {
        let kind = layer.get("kind").and_then(Value::as_str);
        if kind.is_some_and(|kind| kind != "tiled") {
            continue;
        }
        let Some(layout) = layer.get("layout") else {
            continue;
        };
        let blocks = layer.get("blocks").and_then(Value::as_array);
        if let Some(rect) = find_sidebar_in_layout(layout, blocks.map(Vec::as_slice)) {
            return Some(rect);
        }
    }
    None
}

fn find_sidebar_in_layout(node: &Value, blocks: Option<&[Value]>) -> Option<Bounds> {
    if let Some(layout) = node.get("layout")
        && let Some(rect) = find_sidebar_in_layout(layout, blocks)
    {
        return Some(rect);
    }
    if let Some(split) = node.get("split") {
        if let Some(before) = split.get("before")
            && let Some(rect) = find_sidebar_in_layout(before, blocks)
        {
            return Some(rect);
        }
        if let Some(after) = split.get("after")
            && let Some(rect) = find_sidebar_in_layout(after, blocks)
        {
            return Some(rect);
        }
    }
    let block = node
        .get("block_id")
        .and_then(Value::as_str)
        .and_then(|block_id| {
            blocks.and_then(|blocks| {
                blocks
                    .iter()
                    .find(|block| block.get("block_id").and_then(Value::as_str) == Some(block_id))
            })
        });
    let is_panel = block.is_some_and(is_panel_block)
        || node.get("label").and_then(Value::as_str) == Some(PANEL_LABEL)
        || node.get("command").is_some_and(command_is_panel);
    if !is_panel {
        return None;
    }
    parse_rect(node.get("rect")?)
}

fn is_panel_block(block: &Value) -> bool {
    block.get("label").and_then(Value::as_str) == Some(PANEL_LABEL)
        || block.get("command").is_some_and(command_is_panel)
        || block
            .get("options")
            .and_then(|options| options.get("command"))
            .is_some_and(command_is_panel)
}

fn command_is_panel(command: &Value) -> bool {
    match command {
        Value::String(text) => tokens_are_panel(text.split_whitespace()),
        Value::Array(items) => {
            let tokens: Vec<&str> = items.iter().filter_map(Value::as_str).collect();
            tokens_are_panel(tokens.into_iter())
        }
        _ => false,
    }
}

fn tokens_are_panel<'a>(tokens: impl Iterator<Item = &'a str>) -> bool {
    let tokens: Vec<&str> = tokens.collect();
    tokens.windows(2).any(|pair| {
        let binary = pair[0].rsplit('/').next().unwrap_or(pair[0]);
        binary == "rex-explorer" && pair[1] == "panel"
    })
}

fn parse_rect(value: &Value) -> Option<Bounds> {
    let arr = value.as_array()?;
    if arr.len() != 4 {
        return None;
    }
    let mut rect = [0.0; 4];
    for (slot, item) in rect.iter_mut().zip(arr) {
        let number = item.as_f64()?;
        if !number.is_finite() {
            return None;
        }
        *slot = number;
    }
    (rect[2] > 0.0 && rect[3] > 0.0).then_some(rect)
}

fn approx_bounds(a: Bounds, b: Bounds) -> bool {
    a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-9)
}

/// Safety cap on consecutive top-edge push steps while the pointer reports
/// pane row 0.
const MAX_EDGE_PUSH_STEPS: u32 = 200;
/// A one-cell reversal is ignored until a second event confirms it or it
/// persists this long.
const FLIP_CONFIRM_DELAY: Duration = Duration::from_millis(80);

#[derive(Debug, Clone, Copy)]
struct FlipCandidate {
    target: i64,
    first_seen: Instant,
    count: u32,
}

#[derive(Debug, Clone, Copy)]
struct MotionResult {
    col: i64,
    row: i64,
    edge_push: bool,
}

#[derive(Debug, Clone, Copy)]
struct TraceDecision {
    in_flight: bool,
    origin: (i64, i64),
    target: Option<(i64, i64)>,
    applied: Option<(i64, i64)>,
    suppressed: Option<bool>,
    edge_push: bool,
}

#[derive(Debug, Clone, Copy)]
struct DragState {
    grab_x: f64,
    grab_y: f64,
    window_cols: f64,
    window_rows: f64,
    layer_cols: f64,
    layer_rows: f64,
    bounds_w: f64,
    bounds_h: f64,
    origin_col: i64,
    origin_row: i64,
    requested_col: i64,
    requested_row: i64,
    request_started: Option<Instant>,
    in_flight: bool,
    /// Direction of the last applied move on each axis, if any.
    last_col_dir: i64,
    last_row_dir: i64,
    /// Unconfirmed one-cell reversal candidate per axis.
    pending_col_flip: Option<FlipCandidate>,
    pending_row_flip: Option<FlipCandidate>,
    /// Consecutive top-edge push steps while the pointer stays at row 0.
    push_steps: u32,
}

impl DragState {
    fn max_origin(&self) -> (i64, i64) {
        let max_col = ((self.window_cols - self.layer_cols).max(0.0) + 1e-9).floor();
        let max_row = ((self.window_rows - self.layer_rows).max(0.0) + 1e-9).floor();
        (max_col.max(0.0) as i64, max_row.max(0.0) as i64)
    }

    fn clamp_origin(&self, col: i64, row: i64) -> (i64, i64) {
        let (max_col, max_row) = self.max_origin();
        (col.clamp(0, max_col), row.clamp(0, max_row))
    }

    fn bounds_for(&self, col: i64, row: i64) -> Bounds {
        [
            col as f64 / self.window_cols,
            row as f64 / self.window_rows,
            self.bounds_w,
            self.bounds_h,
        ]
    }

    /// Target origin from a motion event, resolved against the landed origin
    /// only. Events while a move is in flight are dropped, and buffered old
    /// frame events are drained when the move lands, so every event reaching
    /// here is in the current frame.
    fn live_target(&mut self, x: f64, y: f64) -> MotionResult {
        let abs_x = self.origin_col as f64 + x;
        let abs_y = self.origin_row as f64 + y;
        self.resolve_motion(y, abs_x, abs_y)
    }

    /// Resolve one motion event at pane `(x, y)` against an absolute cursor
    /// position. The drag handle is the title row (row 1) only, so an event
    /// at pane row 0 unambiguously means the pointer moved above the grab
    /// row. Its absolute position maps to one row above the current origin,
    /// so each new row-0 event requests one more upward step; a stale event
    /// replayed against its original origin maps back to the landed origin
    /// and does not push twice. Once the layer moves up under the pointer
    /// the pane row grows back to >= 1 and the push stops by itself.
    fn resolve_motion(&mut self, y: f64, abs_x: f64, abs_y: f64) -> MotionResult {
        let col = (abs_x - self.grab_x).round() as i64;
        let raw_row = (abs_y - self.grab_y).round() as i64;
        let mut edge_push = false;
        let row = if y == 0.0 {
            if raw_row < self.origin_row {
                if self.push_steps >= MAX_EDGE_PUSH_STEPS {
                    self.origin_row
                } else {
                    self.push_steps += 1;
                    edge_push = true;
                    raw_row
                }
            } else {
                raw_row
            }
        } else {
            self.push_steps = 0;
            raw_row
        };
        let (col, row) = self.clamp_origin(col, row);
        MotionResult {
            col,
            row,
            edge_push,
        }
    }

    /// Apply the one-cell reversal deadband to one axis. A target exactly
    /// one cell opposite to the last applied move is held at the current
    /// origin until a second event confirms it or it persists 80 ms.
    fn accept_axis(
        pending: &mut Option<FlipCandidate>,
        last_dir: i64,
        origin: i64,
        target: i64,
        now: Instant,
    ) -> i64 {
        let delta = target - origin;
        if last_dir == 0 || delta != -last_dir {
            *pending = None;
            return target;
        }
        match pending {
            Some(candidate) if candidate.target == target => {
                candidate.count += 1;
                if candidate.count >= 2
                    || now.saturating_duration_since(candidate.first_seen) >= FLIP_CONFIRM_DELAY
                {
                    *pending = None;
                    target
                } else {
                    origin
                }
            }
            _ => {
                *pending = Some(FlipCandidate {
                    target,
                    first_seen: now,
                    count: 1,
                });
                origin
            }
        }
    }
}

#[derive(Debug, Default)]
pub struct LayerController {
    pub layer: Option<OwnLayer>,
    pub saved_bounds: Bounds,
    pub current_bounds: Bounds,
    pub maximized: bool,
    pane_cells: Option<(usize, usize)>,
    drag: Option<DragState>,
    trace: Option<DragTrace>,
    pending_view: Option<(Option<OwnLayer>, Instant)>,
    pending_save: Option<(Bounds, Instant)>,
    /// Bounds from before an in-flight resize request, restored if it fails.
    pending_resize: Option<(Bounds, Bounds)>,
    /// Whether the current drag already reported a resize failure.
    resize_error_notified: bool,
}

impl LayerController {
    pub fn new(saved_bounds: Bounds) -> Self {
        Self::with_trace(saved_bounds, None)
    }

    pub fn with_trace(saved_bounds: Bounds, trace: Option<DragTrace>) -> Self {
        let saved_bounds = clamp_bounds(saved_bounds);
        Self {
            layer: None,
            saved_bounds,
            current_bounds: saved_bounds,
            maximized: false,
            pane_cells: None,
            drag: None,
            trace,
            pending_view: None,
            pending_save: None,
            pending_resize: None,
            resize_error_notified: false,
        }
    }

    pub fn is_dragging(&self) -> bool {
        self.drag.is_some()
    }

    pub fn trace_mouse_event(&mut self, kind: &str, pos: Option<(usize, usize)>) {
        let Some(trace) = self.trace.as_mut() else {
            return;
        };
        match pos {
            Some((col, row)) => trace.record(format_args!("ev\t{kind}\t{col}\t{row}")),
            None => trace.record(format_args!("ev\t{kind}\t-\t-")),
        }
    }

    fn trace_start(
        &mut self,
        grab: (usize, usize),
        window: (f64, f64),
        source: &str,
        origin: (i64, i64),
        bounds: Bounds,
    ) {
        let Some(trace) = self.trace.as_mut() else {
            return;
        };
        let bounds = fmt_bounds(bounds);
        trace.record(format_args!(
            "start\tgrab={},{}\twindow={:.4},{:.4}\tsource={}\torigin={},{}\tbounds={}",
            grab.0, grab.1, window.0, window.1, source, origin.0, origin.1, bounds
        ));
    }

    fn trace_decide(&mut self, decision: TraceDecision) {
        let Some(trace) = self.trace.as_mut() else {
            return;
        };
        let in_flight = if decision.in_flight { "yes" } else { "no" };
        let target = decision
            .target
            .map_or_else(|| "-".to_string(), |(col, row)| format!("{col},{row}"));
        let applied = decision
            .applied
            .map_or_else(|| "-".to_string(), |(col, row)| format!("{col},{row}"));
        let suppressed = decision
            .suppressed
            .map_or("dropped", |value| if value { "yes" } else { "no" });
        let edge_push = if decision.edge_push { "yes" } else { "no" };
        trace.record(format_args!(
            "decide\tin_flight={in_flight}\torigin={},{}\ttarget={target}\tapplied={applied}\tsuppressed={suppressed}\tedge_push={edge_push}",
            decision.origin.0, decision.origin.1
        ));
    }

    /// Record how many motion events were discarded when a layer move landed.
    pub fn trace_drain(&mut self, count: usize) {
        let Some(trace) = self.trace.as_mut() else {
            return;
        };
        trace.record(format_args!("drain\tcount={count}"));
    }

    fn trace_req(&mut self, origin: (i64, i64), bounds: Bounds) {
        let Some(trace) = self.trace.as_mut() else {
            return;
        };
        let bounds = fmt_bounds(bounds);
        trace.record(format_args!(
            "req\torigin={},{}\tbounds={bounds}",
            origin.0, origin.1
        ));
    }

    fn trace_land(&mut self, elapsed_ms: u128, origin: (i64, i64), read_back: Option<Bounds>) {
        let Some(trace) = self.trace.as_mut() else {
            return;
        };
        match read_back {
            Some(bounds) => {
                let bounds = fmt_bounds(bounds);
                trace.record(format_args!(
                    "land\telapsed_ms={elapsed_ms}\torigin={},{}\tread_back={bounds}",
                    origin.0, origin.1
                ));
            }
            None => trace.record(format_args!(
                "land\telapsed_ms={elapsed_ms}\torigin={},{}\tread_back=-",
                origin.0, origin.1
            )),
        }
    }

    fn trace_end(&mut self, reason: &str) {
        if self.drag.is_none() {
            return;
        }
        let Some(trace) = self.trace.as_mut() else {
            return;
        };
        trace.record(format_args!("end\t{reason}"));
    }

    /// Adopt the pane's rendered size in cells from Rex (`block.method size`).
    /// The layer's cell size divided by its bounds fraction gives the window
    /// size in cells; the pty size is only a fallback.
    pub fn set_pane_cells(&mut self, cols: usize, rows: usize) {
        if cols > 0 && rows > 0 {
            self.pane_cells = Some((cols, rows));
        }
    }

    /// Adopt the layer found at pane start. A layer already at the maximized
    /// bounds keeps the saved normal bounds for restore.
    pub fn set_initial_layer(&mut self, layer: OwnLayer) {
        let maximized = approx_bounds(layer.bounds, MAXIMIZED_BOUNDS);
        if !maximized {
            self.saved_bounds = clamp_bounds(layer.bounds);
        }
        self.current_bounds = clamp_bounds(layer.bounds);
        self.maximized = maximized;
        self.layer = Some(layer);
        if self.drag.is_some() {
            self.trace_end("cancel");
        }
        self.drag = None;
        self.pending_view = None;
        self.pending_save = None;
    }

    pub fn layer_id(&self) -> Option<&str> {
        self.layer.as_ref().map(|layer| layer.layer_id.as_str())
    }

    pub fn is_minimized(&self) -> bool {
        self.layer
            .as_ref()
            .is_some_and(|layer| layer.state == LayerState::Minimized)
    }

    /// Whether the pane is currently on screen (its layer is normal, or the
    /// layer is unknown). Minimized panes do not run background refreshes.
    pub fn is_visible(&self) -> bool {
        self.layer
            .as_ref()
            .is_none_or(|layer| layer.state == LayerState::Normal)
    }

    /// Re-read of the layer after a `session_view_changed` event. Bounds
    /// read while a drag is active are stale relative to the drag's origin;
    /// hold them until release.
    pub fn on_view_changed(&mut self, own: Option<OwnLayer>, now: Instant) {
        if self.drag.is_some() {
            self.pending_view = Some((own, now));
            return;
        }
        self.apply_view(own, now);
    }

    fn apply_view(&mut self, own: Option<OwnLayer>, now: Instant) {
        let Some(new) = own else {
            if self.drag.is_some() {
                self.trace_end("cancel");
            }
            self.layer = None;
            self.drag = None;
            self.pending_view = None;
            return;
        };
        let previous = self.current_bounds;
        let had_layer = self.layer.is_some();
        self.layer = Some(new.clone());
        self.current_bounds = clamp_bounds(new.bounds);
        if !had_layer {
            self.set_initial_layer(new);
            return;
        }
        if approx_bounds(previous, self.current_bounds) {
            return;
        }
        if self.maximized && approx_bounds(self.current_bounds, MAXIMIZED_BOUNDS) {
            return;
        }
        if self.maximized {
            // A native resize while maximized becomes the new normal bounds.
            self.maximized = false;
        }
        self.saved_bounds = self.current_bounds;
        self.pending_save = Some((self.saved_bounds, now));
    }

    /// Start a drag from the title row (row 1) at `(x, y)`. The padding row
    /// above it is not a grab zone. `pane_cols`/`pane_rows` are the pane's
    /// own terminal size, used only when Rex has not reported the pane's
    /// rendered cells yet.
    pub fn drag_start(&mut self, x: usize, y: usize, pane_cols: usize, pane_rows: usize) -> bool {
        if y != 1 {
            return false;
        }
        let Some(layer) = &self.layer else {
            return false;
        };
        if layer.state != LayerState::Normal {
            return false;
        }
        if self.maximized {
            self.maximized = false;
        }
        let (layer_cols, layer_rows, source) = match self.pane_cells {
            Some((cols, rows)) => (cols, rows, "rex"),
            None => (pane_cols, pane_rows, "fallback"),
        };
        let layer_cols = layer_cols.max(1) as f64;
        let layer_rows = layer_rows.max(1) as f64;
        self.resize_error_notified = false;
        let bounds = self.current_bounds;
        let window_cols = (layer_cols / bounds[2]).max(1.0);
        let window_rows = (layer_rows / bounds[3]).max(1.0);
        let mut drag = DragState {
            grab_x: x as f64,
            grab_y: y as f64,
            window_cols,
            window_rows,
            layer_cols,
            layer_rows,
            bounds_w: bounds[2],
            bounds_h: bounds[3],
            origin_col: 0,
            origin_row: 0,
            requested_col: 0,
            requested_row: 0,
            request_started: None,
            in_flight: false,
            last_col_dir: 0,
            last_row_dir: 0,
            pending_col_flip: None,
            pending_row_flip: None,
            push_steps: 0,
        };
        let origin_col = (bounds[0] * window_cols).round() as i64;
        let origin_row = (bounds[1] * window_rows).round() as i64;
        let (origin_col, origin_row) = drag.clamp_origin(origin_col, origin_row);
        drag.origin_col = origin_col;
        drag.origin_row = origin_row;
        drag.requested_col = origin_col;
        drag.requested_row = origin_row;
        self.drag = Some(drag);
        self.pending_view = None;
        self.trace_mouse_event("press", Some((x, y)));
        self.trace_start(
            (x, y),
            (window_cols, window_rows),
            source,
            (origin_col, origin_row),
            bounds,
        );
        true
    }

    pub fn drag_cancel(&mut self) {
        self.drag_end("cancel");
    }

    pub fn drag_end(&mut self, reason: &str) {
        if self.drag.is_some() {
            self.trace_end(reason);
        }
        let was_dragging = self.drag.take().is_some();
        if was_dragging && let Some((own, now)) = self.pending_view.take() {
            self.apply_view(own, now);
        }
    }

    /// Apply a drag motion in absolute window cells. The layer's origin is
    /// tracked as whole cells; requested bounds are `origin / window_cells`.
    /// While a previous `resize_layer` is in flight, motion events are
    /// dropped: their pane coordinates may be in the old frame or the new
    /// one, and the drain at `finish_resize` discards anything buffered.
    pub fn drag_move(&mut self, x: usize, y: usize, now: Instant) -> Option<Bounds> {
        let in_flight = self.drag.as_ref()?.in_flight;
        if in_flight {
            let origin = {
                let drag = self.drag.as_ref()?;
                (drag.origin_col, drag.origin_row)
            };
            if self.trace.is_some() {
                self.trace_decide(TraceDecision {
                    in_flight: true,
                    origin,
                    target: None,
                    applied: None,
                    suppressed: None,
                    edge_push: false,
                });
            }
            return None;
        }
        let (origin, motion) = {
            let drag = self.drag.as_mut()?;
            let origin = (drag.origin_col, drag.origin_row);
            let motion = drag.live_target(x as f64, y as f64);
            (origin, motion)
        };
        self.issue_move(motion, origin, now)
    }

    fn issue_move(
        &mut self,
        motion: MotionResult,
        origin: (i64, i64),
        now: Instant,
    ) -> Option<Bounds> {
        let previous_bounds = (self.current_bounds, self.saved_bounds);
        let (col, row, suppressed, bounds) = {
            let drag = self.drag.as_mut()?;
            if drag.in_flight {
                return None;
            }
            let col = DragState::accept_axis(
                &mut drag.pending_col_flip,
                drag.last_col_dir,
                drag.origin_col,
                motion.col,
                now,
            );
            let row = DragState::accept_axis(
                &mut drag.pending_row_flip,
                drag.last_row_dir,
                drag.origin_row,
                motion.row,
                now,
            );
            if col == drag.origin_col && row == drag.origin_row {
                (col, row, true, None)
            } else {
                let delta_col = col - drag.origin_col;
                let delta_row = row - drag.origin_row;
                if delta_col != 0 {
                    drag.last_col_dir = delta_col.signum();
                }
                if delta_row != 0 {
                    drag.last_row_dir = delta_row.signum();
                }
                drag.in_flight = true;
                drag.requested_col = col;
                drag.requested_row = row;
                drag.request_started = Some(Instant::now());
                let bounds = drag.bounds_for(col, row);
                (col, row, false, Some(bounds))
            }
        };
        if self.trace.is_some() {
            self.trace_decide(TraceDecision {
                in_flight: false,
                origin,
                target: Some((motion.col, motion.row)),
                applied: Some((col, row)),
                suppressed: Some(suppressed),
                edge_push: motion.edge_push,
            });
        }
        let bounds = bounds?;
        self.pending_resize = Some(previous_bounds);
        self.current_bounds = bounds;
        self.maximized = false;
        self.saved_bounds = bounds;
        self.pending_save = Some((bounds, now));
        if self.trace.is_some() {
            self.trace_req((col, row), bounds);
        }
        Some(bounds)
    }

    /// A resize landed. Adopt the requested (or read-back) origin. Buffered
    /// old-frame motion has already been drained by the pane, so nothing is
    /// replayed: the next motion event resolves against this landed origin.
    pub fn finish_resize(&mut self) {
        self.finish_resize_with(None);
    }

    /// Like `finish_resize`, but prefers Rex's read-back bounds when given.
    pub fn finish_resize_with(&mut self, read_back: Option<Bounds>) {
        let in_flight = self.drag.as_ref().is_some_and(|drag| drag.in_flight);
        if !in_flight {
            self.pending_resize = None;
            return;
        }
        let (landed_bounds, land) = {
            let Some(drag) = self.drag.as_mut() else {
                return;
            };
            if !drag.in_flight {
                return;
            }
            let requested = (drag.requested_col, drag.requested_row);
            let new_origin = match read_back {
                Some(bounds) => (
                    (bounds[0] * drag.window_cols).round() as i64,
                    (bounds[1] * drag.window_rows).round() as i64,
                ),
                None => requested,
            };
            let (col, row) = drag.clamp_origin(new_origin.0, new_origin.1);
            drag.origin_col = col;
            drag.origin_row = row;
            drag.in_flight = false;
            let elapsed_ms = drag
                .request_started
                .take()
                .map(|started| {
                    Instant::now()
                        .saturating_duration_since(started)
                        .as_millis()
                })
                .unwrap_or(0);
            let land = (elapsed_ms, (col, row), read_back);
            let landed_bounds = read_back.map(|_| drag.bounds_for(col, row));
            (landed_bounds, land)
        };
        self.pending_resize = None;
        if self.trace.is_some() {
            self.trace_land(land.0, land.1, land.2);
        }
        if let Some(bounds) = landed_bounds {
            self.current_bounds = bounds;
            self.saved_bounds = bounds;
            self.pending_save = Some((bounds, Instant::now()));
        }
    }

    /// A layer move failed: restore the origin and bounds from before the
    /// request, skip the pending save, and report whether this drag still
    /// needs the footer notice (first failure only).
    pub fn fail_resize(&mut self) -> bool {
        let Some((previous_bounds, previous_saved)) = self.pending_resize.take() else {
            return false;
        };
        if let Some(drag) = self.drag.as_mut()
            && drag.in_flight
        {
            drag.in_flight = false;
            drag.requested_col = drag.origin_col;
            drag.requested_row = drag.origin_row;
            drag.request_started = None;
        }
        self.current_bounds = previous_bounds;
        self.saved_bounds = previous_saved;
        self.pending_save = None;
        let first = !self.resize_error_notified;
        self.resize_error_notified = true;
        first
    }

    pub fn resize_in_flight(&self) -> bool {
        self.drag.is_some_and(|drag| drag.in_flight)
    }

    /// Target of a maximize/restore request without calling Rex.
    pub fn toggle_target(&self) -> Option<(String, Bounds, bool)> {
        let layer_id = self.layer.as_ref()?.layer_id.clone();
        if self.maximized {
            Some((layer_id, self.saved_bounds, false))
        } else {
            Some((layer_id, MAXIMIZED_BOUNDS, true))
        }
    }

    /// Apply the result of a maximize/restore resize.
    pub fn apply_toggle(&mut self, bounds: Bounds, maximized: bool) {
        self.current_bounds = bounds;
        self.maximized = maximized;
    }

    pub fn note_minimized(&mut self) {
        if let Some(layer) = self.layer.as_mut() {
            layer.state = LayerState::Minimized;
        }
        if self.drag.is_some() {
            self.trace_end("cancel");
        }
        self.drag = None;
        self.pending_view = None;
    }

    pub fn toggle_maximize(&mut self, rex: &dyn RexLayer, session: &str) -> Result<()> {
        let Some((layer_id, target, maximized)) = self.toggle_target() else {
            return Ok(());
        };
        rex.resize_layer(session, &layer_id, target)?;
        self.apply_toggle(target, maximized);
        Ok(())
    }

    pub fn minimize(&mut self, rex: &dyn RexLayer, session: &str) -> Result<()> {
        let Some(layer_id) = self.layer_id().map(str::to_string) else {
            return Ok(());
        };
        rex.set_layer_state(session, &layer_id, LayerState::Minimized, false)?;
        self.note_minimized();
        Ok(())
    }

    pub fn close(&mut self, rex: &dyn RexLayer, session: &str) -> Result<()> {
        let Some(layer_id) = self.layer_id().map(str::to_string) else {
            return Ok(());
        };
        rex.close_layer(session, &layer_id)
    }

    /// Return the settled bounds once the quiet period has elapsed.
    pub fn poll_save(&mut self, now: Instant) -> Option<Bounds> {
        let (bounds, since) = self.pending_save?;
        if now.saturating_duration_since(since) < SAVE_DEBOUNCE {
            return None;
        }
        self.pending_save = None;
        Some(bounds)
    }
}

/// Bounds preference file in the existing data directory.
pub fn bounds_path(data_dir: &Path) -> PathBuf {
    data_dir.join("git-workspace-bounds.json")
}

pub fn load_bounds(path: &Path) -> Option<Bounds> {
    let raw = std::fs::read_to_string(path).ok()?;
    let value: Value = serde_json::from_str(&raw).ok()?;
    let bounds = parse_bounds(value.get("bounds")?)?;
    Some(clamp_bounds(bounds))
}

pub fn save_bounds(path: &Path, bounds: Bounds) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let payload = json!({ "bounds": bounds }).to_string();
    let unique = path.with_extension(format!(
        "{}.{}.tmp",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::write(&unique, payload)?;
    match std::fs::rename(&unique, path) {
        Ok(()) => Ok(()),
        Err(err) => {
            let _ = std::fs::remove_file(&unique);
            Err(err)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::Mutex;

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    struct RestoreEnv(Option<std::ffi::OsString>);

    impl Drop for RestoreEnv {
        fn drop(&mut self) {
            match &self.0 {
                Some(value) => unsafe { std::env::set_var(DRAG_TRACE_ENV, value) },
                None => unsafe { std::env::remove_var(DRAG_TRACE_ENV) },
            }
        }
    }

    #[derive(Debug, Clone, PartialEq)]
    enum Call {
        Resize {
            session: String,
            layer: String,
            bounds: Bounds,
        },
        SetState {
            session: String,
            layer: String,
            state: LayerState,
            focus: bool,
        },
        Close {
            session: String,
            layer: String,
        },
    }

    struct FakeRex {
        view: Value,
        calls: Mutex<Vec<Call>>,
        resize_error: Option<String>,
    }

    impl FakeRex {
        fn new(view: Value) -> Self {
            Self {
                view,
                calls: Mutex::new(Vec::new()),
                resize_error: None,
            }
        }

        fn failing_resize(view: Value, error: &str) -> Self {
            Self {
                view,
                calls: Mutex::new(Vec::new()),
                resize_error: Some(error.to_string()),
            }
        }

        fn calls(&self) -> Vec<Call> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl RexLayer for FakeRex {
        fn session_view(&self, _session_id: &str) -> Result<Value> {
            Ok(self.view.clone())
        }

        fn block_size(&self, _session_id: &str, _block_id: &str) -> Result<(usize, usize)> {
            Ok((50, 20))
        }

        fn resize_layer(&self, session_id: &str, layer_id: &str, bounds: Bounds) -> Result<()> {
            self.calls.lock().unwrap().push(Call::Resize {
                session: session_id.to_string(),
                layer: layer_id.to_string(),
                bounds,
            });
            if let Some(error) = &self.resize_error {
                bail!("{error}");
            }
            Ok(())
        }

        fn set_layer_state(
            &self,
            session_id: &str,
            layer_id: &str,
            state: LayerState,
            focus: bool,
        ) -> Result<()> {
            self.calls.lock().unwrap().push(Call::SetState {
                session: session_id.to_string(),
                layer: layer_id.to_string(),
                state,
                focus,
            });
            Ok(())
        }

        fn close_layer(&self, session_id: &str, layer_id: &str) -> Result<()> {
            self.calls.lock().unwrap().push(Call::Close {
                session: session_id.to_string(),
                layer: layer_id.to_string(),
            });
            Ok(())
        }

        fn spawn_events(
            &self,
            _session_id: &str,
            _own_block: &str,
            _sink: mpsc::Sender<LayerEvent>,
        ) -> Option<Box<dyn LayerEventStream>> {
            None
        }
    }

    fn view_fixture() -> Value {
        json!({
            "windows": [
                {
                    "window_id": "window:w1",
                    "layers": [
                        {
                            "layer_id": "layer:tiled",
                            "kind": "tiled",
                            "bounds": [0, 0, 1, 1],
                            "blocks": [{"block_id": "block:term", "label": "shell"}]
                        },
                        {
                            "layer_id": "layer:git",
                            "kind": "floating",
                            "state": null,
                            "bounds": [0.2, 0.1, 0.5, 0.6],
                            "blocks": [{"block_id": "block:git", "label": WORKSPACE_LABEL}]
                        }
                    ]
                }
            ]
        })
    }

    fn own_layer() -> OwnLayer {
        OwnLayer {
            window_id: "window:w1".into(),
            layer_id: "layer:git".into(),
            bounds: [0.2, 0.1, 0.5, 0.6],
            state: LayerState::Normal,
        }
    }

    #[test]
    fn finds_own_layer_from_session_view_fixture() {
        let found = find_own_layer(&view_fixture(), "block:git").expect("own layer");
        assert_eq!(found.window_id, "window:w1");
        assert_eq!(found.layer_id, "layer:git");
        assert_eq!(found.bounds, [0.2, 0.1, 0.5, 0.6]);
        assert_eq!(found.state, LayerState::Normal);
        assert!(find_own_layer(&view_fixture(), "block:other").is_none());

        let minimized = json!({
            "windows": [{
                "window_id": "window:w1",
                "layers": [{
                    "layer_id": "layer:git",
                    "kind": "floating",
                    "state": "minimized",
                    "bounds": [0.2, 0.1, 0.5, 0.6],
                    "blocks": [{"block_id": "block:git"}]
                }]
            }]
        });
        assert_eq!(
            find_own_layer(&minimized, "block:git").unwrap().state,
            LayerState::Minimized
        );
    }

    #[test]
    fn drag_trace_is_off_when_unset_and_records_a_simulated_drag_when_set() {
        let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("drag-trace.log");
        let _restore = RestoreEnv(std::env::var_os(DRAG_TRACE_ENV));
        unsafe { std::env::remove_var(DRAG_TRACE_ENV) };

        let mut off = LayerController::with_trace(DEFAULT_BOUNDS, DragTrace::from_env());
        off.set_pane_cells(50, 20);
        off.set_initial_layer(own_layer());
        let t0 = Instant::now();
        assert!(off.drag_start(10, 1, 50, 20));
        assert!(off.drag_move(20, 1, t0).is_some());
        off.finish_resize();
        off.drag_end("release");
        assert!(!path.exists(), "trace unset must not create a file");

        unsafe { std::env::set_var(DRAG_TRACE_ENV, &path) };
        let mut ctl = LayerController::with_trace(DEFAULT_BOUNDS, DragTrace::from_env());
        ctl.set_pane_cells(50, 20);
        ctl.set_initial_layer(own_layer());
        let t0 = Instant::now();
        assert!(ctl.drag_start(10, 1, 50, 20));
        assert!(ctl.drag_move(20, 1, t0).is_some());
        assert!(ctl.drag_move(25, 1, t0).is_none());
        assert!(ctl.drag_move(30, 1, t0).is_none());
        ctl.trace_drain(2);
        ctl.finish_resize();
        ctl.trace_mouse_event("hover", Some((12, 1)));
        ctl.drag_end("release");

        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let text = std::fs::read_to_string(&path).unwrap();
        let records: Vec<&str> = text
            .lines()
            .map(|line| line.split('\t').nth(1).unwrap())
            .collect();
        for expected in ["ev", "start", "decide", "req", "drain", "land", "end"] {
            assert!(records.contains(&expected), "missing {expected}: {text}");
        }
        assert!(text.contains("\tev\tpress\t10\t1"), "{text}");
        assert!(text.contains("\tstart\tgrab=10,1"), "{text}");
        assert!(text.contains("\tsource=rex"), "{text}");
        assert!(text.contains("\tdecide\tin_flight=yes"), "{text}");
        assert!(text.contains("\tdrain\tcount=2"), "{text}");
        assert!(text.contains("\treq\torigin="), "{text}");
        assert!(text.contains("\tland\telapsed_ms="), "{text}");
        assert!(!text.contains("candidates="), "{text}");
        assert!(text.contains("\tend\trelease"), "{text}");
    }

    #[test]
    fn failed_resize_restores_bounds_skips_save_and_notifies_once_per_drag() {
        let bounds = [0.2, 0.1, 0.5, 0.6];
        let mut ctl = LayerController::new(bounds);
        ctl.set_pane_cells(50, 24);
        ctl.set_initial_layer(OwnLayer {
            bounds,
            ..own_layer()
        });
        let rex = FakeRex::failing_resize(view_fixture(), "rex unavailable");
        let t0 = Instant::now();
        assert!(ctl.drag_start(10, 1, 50, 24));
        let requested = ctl.drag_move(15, 1, t0).expect("move");
        assert!((requested[0] - 0.25).abs() < 1e-9, "{requested:?}");
        assert!(ctl.resize_in_flight());
        let result = rex
            .resize_layer("session:s", "layer:git", requested)
            .map_err(|error| error.to_string());
        assert_eq!(result, Err("rex unavailable".to_string()));
        assert!(
            ctl.fail_resize(),
            "first failure in the drag shows a notice"
        );
        assert!(!ctl.resize_in_flight());
        assert_eq!(ctl.current_bounds, bounds);
        assert_eq!(ctl.saved_bounds, bounds);
        assert!(
            ctl.poll_save(t0 + Duration::from_secs(1)).is_none(),
            "failed move must not be saved"
        );
        // The failed move did not move the drag origin: the same motion
        // resolves against the original origin and requests the same bounds.
        let retried = ctl.drag_move(15, 1, t0).expect("retry after failure");
        assert!((retried[0] - 0.25).abs() < 1e-9, "{retried:?}");
        assert!(
            !ctl.fail_resize(),
            "a second failure in the same drag shows no second notice"
        );
        assert_eq!(ctl.current_bounds, bounds);
    }

    #[test]
    fn drag_trace_open_refuses_symlinks_and_unsafe_files() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("target.log");
        std::fs::write(&target, b"original").unwrap();
        let link = tmp.path().join("link.log");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(DragTrace::open(&link).is_err(), "symlink must be refused");
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "original");

        let dir = tmp.path().join("dir.log");
        std::fs::create_dir(&dir).unwrap();
        assert!(DragTrace::open(&dir).is_err(), "directory must be refused");

        let loose = tmp.path().join("loose.log");
        std::fs::write(&loose, b"").unwrap();
        std::fs::set_permissions(&loose, std::fs::Permissions::from_mode(0o644)).unwrap();
        DragTrace::open(&loose).unwrap();
        let mode = std::fs::metadata(&loose).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "owned trace file is tightened to 0600");

        assert!(validate_trace_file(false, 501, 501).is_err(), "non-regular");
        let foreign = validate_trace_file(true, 501, 502).expect_err("foreign owner");
        assert!(foreign.to_string().contains("another user"), "{foreign}");
        assert!(validate_trace_file(true, 501, 501).is_ok());
    }

    #[test]
    fn drag_trace_env_disables_trace_for_a_symlink_path() {
        let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("target.log");
        std::fs::write(&target, b"keep").unwrap();
        let link = tmp.path().join("link.log");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let _restore = RestoreEnv(std::env::var_os(DRAG_TRACE_ENV));
        unsafe { std::env::set_var(DRAG_TRACE_ENV, &link) };
        assert!(DragTrace::from_env().is_none());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "keep");
    }

    #[test]
    fn drag_throttle_drops_motion_in_flight_and_uses_landed_origin() {
        let mut ctl = LayerController::new(DEFAULT_BOUNDS);
        ctl.set_initial_layer(own_layer());
        // bounds w=0.5 over a 50-col pane -> a 100-col window.
        assert!(ctl.drag_start(10, 1, 50, 20));
        let t0 = Instant::now();
        let first = ctl.drag_move(20, 1, t0).expect("first motion");
        assert!((first[0] - 0.3).abs() < 1e-9, "moved 10/100: {first:?}");
        assert!(ctl.resize_in_flight());
        // Motion while in flight is dropped, not remembered or replayed.
        assert!(
            ctl.drag_move(25, 1, t0).is_none(),
            "no resize while in flight"
        );
        assert!(
            ctl.drag_move(30, 1, t0).is_none(),
            "motion while in flight is dropped"
        );
        ctl.finish_resize();
        assert!(!ctl.resize_in_flight());
        assert!((ctl.current_bounds[0] - 0.3).abs() < 1e-9);
        // The first move landed at origin 30, so pane col 20 is absolute 50
        // and target 40 -> +0.4. Using the old origin 20 would give 0.3.
        let second = ctl.drag_move(20, 1, t0).expect("post-drain motion");
        assert!(
            (second[0] - 0.4).abs() < 1e-9,
            "next event uses the landed origin only: {second:?}"
        );
        ctl.finish_resize();
        ctl.drag_cancel();
        assert!(ctl.drag_move(40, 1, t0).is_none(), "release cancels drag");
    }

    #[test]
    fn motion_without_a_title_press_never_moves_the_layer() {
        let mut ctl = LayerController::new(DEFAULT_BOUNDS);
        ctl.set_initial_layer(own_layer());
        let t0 = Instant::now();
        // Hover and drag motion before any title-row left press are ignored.
        assert!(ctl.drag_move(20, 1, t0).is_none());
        assert!(ctl.drag_start(10, 1, 50, 20));
        assert!(ctl.drag_move(20, 1, t0).is_some());
        // A release cancels the drag; later motion cannot move the layer.
        ctl.drag_cancel();
        assert!(ctl.drag_move(40, 1, t0).is_none());
    }

    #[test]
    fn drag_clamps_inside_the_window() {
        let mut ctl = LayerController::new(DEFAULT_BOUNDS);
        ctl.set_initial_layer(own_layer());
        let t0 = Instant::now();
        assert!(ctl.drag_start(10, 1, 50, 24));
        let far_left = ctl.drag_move(0, 0, t0).expect("move");
        assert!(far_left[0] >= 0.0 && far_left[1] >= 0.0, "{far_left:?}");
        // Motion at the top row starts the edge push; drain it to the top.
        ctl.finish_resize();
        let far_right = ctl.drag_move(1000, 1000, t0).expect("move");
        assert!((far_right[0] - 0.5).abs() < 1e-9, "{far_right:?}");
        assert!((far_right[1] - 0.4).abs() < 1e-9, "{far_right:?}");
        assert!(far_right[0] + far_right[2] <= 1.0 + 1e-9);
        assert!(far_right[1] + far_right[3] <= 1.0 + 1e-9);
    }

    #[test]
    fn visibility_follows_the_layer_state() {
        let mut ctl = LayerController::new(DEFAULT_BOUNDS);
        assert!(ctl.is_visible(), "unknown layer is treated as visible");
        ctl.set_initial_layer(own_layer());
        assert!(ctl.is_visible());
        ctl.note_minimized();
        assert!(!ctl.is_visible(), "minimized pane is not visible");
    }

    #[test]
    fn maximize_toggle_restores_saved_bounds() {
        let saved = [0.2, 0.1, 0.5, 0.6];
        let mut ctl = LayerController::new(saved);
        ctl.set_initial_layer(own_layer());
        let rex = FakeRex::new(view_fixture());

        ctl.toggle_maximize(&rex, "session:s").unwrap();
        assert!(ctl.maximized);
        assert_eq!(ctl.current_bounds, MAXIMIZED_BOUNDS);
        ctl.toggle_maximize(&rex, "session:s").unwrap();
        assert!(!ctl.maximized);
        assert_eq!(ctl.current_bounds, saved);
        assert_eq!(
            rex.calls(),
            vec![
                Call::Resize {
                    session: "session:s".into(),
                    layer: "layer:git".into(),
                    bounds: MAXIMIZED_BOUNDS,
                },
                Call::Resize {
                    session: "session:s".into(),
                    layer: "layer:git".into(),
                    bounds: saved,
                },
            ]
        );
    }

    #[test]
    fn minimize_and_close_call_rex_with_session() {
        let mut ctl = LayerController::new(DEFAULT_BOUNDS);
        ctl.set_initial_layer(own_layer());
        let rex = FakeRex::new(view_fixture());
        ctl.minimize(&rex, "session:s").unwrap();
        assert!(ctl.is_minimized());
        ctl.close(&rex, "session:s").unwrap();
        assert_eq!(
            rex.calls(),
            vec![
                Call::SetState {
                    session: "session:s".into(),
                    layer: "layer:git".into(),
                    state: LayerState::Minimized,
                    focus: false,
                },
                Call::Close {
                    session: "session:s".into(),
                    layer: "layer:git".into(),
                },
            ]
        );
    }

    #[test]
    fn bounds_persistence_debounces_500ms() {
        let mut ctl = LayerController::new(DEFAULT_BOUNDS);
        ctl.set_initial_layer(own_layer());
        let t0 = Instant::now();
        assert!(ctl.drag_start(10, 1, 50, 20));
        let bounds = ctl.drag_move(20, 1, t0).expect("move");
        assert!(ctl.poll_save(t0 + Duration::from_millis(499)).is_none());
        assert_eq!(ctl.poll_save(t0 + Duration::from_millis(500)), Some(bounds));
        assert!(ctl.poll_save(t0 + Duration::from_secs(1)).is_none());
    }

    #[test]
    fn bounds_file_round_trips_and_rejects_bad_data() {
        let tmp = tempfile::tempdir().unwrap();
        let path = bounds_path(tmp.path());
        assert_eq!(load_bounds(&path), None);
        let bounds = [0.11, 0.22, 0.33, 0.44];
        save_bounds(&path, bounds).unwrap();
        assert_eq!(load_bounds(&path), Some(bounds));
        std::fs::write(&path, "{\"bounds\":[0,0,0,0]}").unwrap();
        assert_eq!(load_bounds(&path), None);
        std::fs::write(&path, "not json").unwrap();
        assert_eq!(load_bounds(&path), None);
    }

    #[test]
    fn native_resize_schedules_bounds_save() {
        let mut ctl = LayerController::new(DEFAULT_BOUNDS);
        ctl.set_initial_layer(own_layer());
        let t0 = Instant::now();
        let mut resized = own_layer();
        resized.bounds = [0.3, 0.2, 0.4, 0.5];
        ctl.on_view_changed(Some(resized.clone()), t0);
        assert_eq!(ctl.current_bounds, resized.bounds);
        assert_eq!(
            ctl.poll_save(t0 + Duration::from_millis(500)),
            Some(resized.bounds)
        );
    }

    #[test]
    fn layer_worker_runs_rex_calls_off_the_calling_thread() {
        let rex: Arc<dyn RexLayer> = Arc::new(FakeRex::new(view_fixture()));
        let worker = LayerWorker::spawn(rex, "session:s".into());
        assert!(worker.submit(LayerJob::ReadView));
        match worker.recv_timeout(Duration::from_secs(2)).unwrap() {
            LayerJobResult::View(Ok(view)) => {
                assert!(find_own_layer(&view, "block:git").is_some())
            }
            other => panic!("expected view result, got {other:?}"),
        }
        assert!(worker.submit(LayerJob::ReadPaneSize {
            block_id: "block:git".into()
        }));
        match worker.recv_timeout(Duration::from_secs(2)).unwrap() {
            LayerJobResult::PaneSize(Ok(size)) => assert_eq!(size, (50, 20)),
            other => panic!("expected pane size result, got {other:?}"),
        }
        assert!(worker.submit(LayerJob::Minimize {
            layer_id: "layer:git".into()
        }));
        match worker.recv_timeout(Duration::from_secs(2)).unwrap() {
            LayerJobResult::Minimize(Ok(())) => {}
            other => panic!("expected minimize result, got {other:?}"),
        }
        assert!(worker.submit(LayerJob::Close {
            layer_id: "layer:git".into()
        }));
        match worker.recv_timeout(Duration::from_secs(2)).unwrap() {
            LayerJobResult::Close(Ok(())) => {}
            other => panic!("expected close result, got {other:?}"),
        }
    }

    #[test]
    fn classifies_own_block_closed_and_view_changed_events() {
        let own = "block:own";
        let view_line = r#"{"type":"session_event","payload":{"session_id":"session:s","event":{"type":"session_view_changed","payload":{"revision":2}}}}"#;
        assert_eq!(
            classify_event_line(view_line, own),
            Some(LayerEvent::SessionViewChanged)
        );
        let own_closed = r#"{"type":"session_event","payload":{"session_id":"session:s","event":{"type":"block_closed","payload":{"block_id":"block:own"}}}}"#;
        assert_eq!(
            classify_event_line(own_closed, own),
            Some(LayerEvent::BlockClosed)
        );
        let other_closed = r#"{"type":"session_event","payload":{"session_id":"session:s","event":{"type":"block_closed","payload":{"block_id":"block:other"}}}}"#;
        assert_eq!(classify_event_line(other_closed, own), None);
        assert_eq!(classify_event_line("not json", own), None);
    }

    #[test]
    fn finish_resize_prefers_read_back_bounds() {
        let bounds = [0.2, 0.1, 0.5, 0.6];
        let mut ctl = LayerController::new(bounds);
        ctl.set_pane_cells(50, 24);
        ctl.set_initial_layer(OwnLayer {
            bounds,
            ..own_layer()
        });
        let t0 = Instant::now();
        assert!(ctl.drag_start(10, 1, 50, 24));
        let first = ctl.drag_move(20, 1, t0).expect("move");
        assert!((first[0] - 0.3).abs() < 1e-9, "{first:?}");
        let read_back = [0.29, 0.1, 0.5, 0.6];
        ctl.finish_resize_with(Some(read_back));
        assert!(
            (ctl.current_bounds[0] - 0.29).abs() < 1e-9,
            "{:?}",
            ctl.current_bounds
        );
        assert!(
            (ctl.current_bounds[1] - 0.1).abs() < 1e-9,
            "{:?}",
            ctl.current_bounds
        );
    }

    #[test]
    fn view_changed_bounds_are_deferred_until_release() {
        let bounds = [0.2, 0.1, 0.5, 0.6];
        let mut ctl = LayerController::new(bounds);
        ctl.set_pane_cells(50, 24);
        ctl.set_initial_layer(OwnLayer {
            bounds,
            ..own_layer()
        });
        let t0 = Instant::now();
        assert!(ctl.drag_start(10, 1, 50, 24));
        let moved = ctl.drag_move(20, 1, t0).expect("move");
        assert!((moved[0] - 0.3).abs() < 1e-9);
        let mut stale = own_layer();
        stale.bounds = [0.4, 0.2, 0.5, 0.6];
        ctl.on_view_changed(Some(stale.clone()), t0);
        assert!(
            (ctl.current_bounds[0] - 0.3).abs() < 1e-9,
            "drag origin kept while dragging: {:?}",
            ctl.current_bounds
        );
        ctl.drag_cancel();
        assert_eq!(ctl.current_bounds, stale.bounds);
    }

    fn snap_origin(bounds: Bounds, window: (usize, usize)) -> (i64, i64) {
        (
            (bounds[0] * window.0 as f64).round() as i64,
            (bounds[1] * window.1 as f64).round() as i64,
        )
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum EdgeMode {
        /// The terminal clamps y to the pane's top row above the pane.
        Clamp,
        /// The terminal sends no motion events above the pane.
        Drop,
    }

    struct SimResult {
        final_origin: (i64, i64),
        actual_origins: Vec<(i64, i64)>,
        requested_origins: Vec<(i64, i64)>,
        final_bounds: Bounds,
        requests_after_release: usize,
    }

    #[derive(Debug, Clone, Copy)]
    struct SimSetup {
        window: (usize, usize),
        layer: (usize, usize),
        origin: (i64, i64),
        grab: (usize, usize),
        chrome: (i64, i64),
        edge: EdgeMode,
        release_after_path: bool,
    }

    fn sim_setup(
        window: (usize, usize),
        layer: (usize, usize),
        origin: (i64, i64),
        grab: (usize, usize),
        chrome: (i64, i64),
    ) -> SimSetup {
        SimSetup {
            window,
            layer,
            origin,
            grab,
            chrome,
            edge: EdgeMode::Clamp,
            release_after_path: false,
        }
    }

    #[derive(Debug, Clone, Copy)]
    struct SimConfig {
        /// Time from Rex applying a move (t_a) until ResizeFinished reaches
        /// the pane (t_r).
        ack_delay_ms: u64,
        /// Motion events left unread in the pty buffer while the pane reads.
        backlog: usize,
    }

    fn sim_configs() -> Vec<SimConfig> {
        let mut configs = Vec::new();
        for ack_delay_ms in [0u64, 5, 20] {
            for backlog in [0usize, 3, 10] {
                configs.push(SimConfig {
                    ack_delay_ms,
                    backlog,
                });
            }
        }
        configs
    }

    /// Milliseconds between terminal motion events (roughly a trackpad).
    const SIM_EVENT_MS: u64 = 8;

    /// Deterministic drag simulator with an explicit pty buffer.
    ///
    /// The fake terminal writes events into the buffer with pane coordinates
    /// computed from the layer's actual origin at production time. Rex
    /// applies a move at t_a = request time and ResizeFinished reaches the
    /// pane at t_r = t_a + ack_delay; events produced before t_a are in the
    /// old frame, after t_a in the new frame. The pane reads the buffer in
    /// order, leaving `backlog` newest events unread; at t_r it drains and
    /// discards the buffered motion (keeping only a release).
    fn simulate_drag(setup: SimSetup, config: SimConfig, path: &[(i64, i64)]) -> SimResult {
        let release_after_path = setup.release_after_path;
        let mut run = SimRun::new(setup, config);
        for &cursor in path {
            run.produce(cursor);
        }
        run.settle();
        let requests_after_release = 0usize;
        if release_after_path {
            run.ctl.drag_cancel();
        }
        SimResult {
            final_origin: run.actual,
            actual_origins: run.actual_origins,
            requested_origins: run.requested_origins,
            final_bounds: run.ctl.current_bounds,
            requests_after_release,
        }
    }

    struct SimRun {
        setup: SimSetup,
        config: SimConfig,
        ctl: LayerController,
        actual: (i64, i64),
        pending_finish_ms: Option<u64>,
        buffer: std::collections::VecDeque<(usize, usize)>,
        actual_origins: Vec<(i64, i64)>,
        requested_origins: Vec<(i64, i64)>,
        base_time: Instant,
        now_ms: u64,
    }

    impl SimRun {
        fn new(setup: SimSetup, config: SimConfig) -> Self {
            let SimSetup {
                window,
                layer,
                origin,
                grab,
                ..
            } = setup;
            let bounds = [
                origin.0 as f64 / window.0 as f64,
                origin.1 as f64 / window.1 as f64,
                layer.0 as f64 / window.0 as f64,
                layer.1 as f64 / window.1 as f64,
            ];
            let mut ctl = LayerController::new(bounds);
            ctl.set_pane_cells(layer.0, layer.1);
            ctl.set_initial_layer(OwnLayer {
                window_id: "window:w".into(),
                layer_id: "layer:l".into(),
                bounds,
                state: LayerState::Normal,
            });
            assert!(ctl.drag_start(grab.0, grab.1, layer.0, layer.1));
            Self {
                setup,
                config,
                ctl,
                actual: origin,
                pending_finish_ms: None,
                buffer: std::collections::VecDeque::new(),
                actual_origins: vec![origin],
                requested_origins: vec![origin],
                base_time: Instant::now(),
                now_ms: 0,
            }
        }

        fn now(&self) -> Instant {
            self.base_time + Duration::from_millis(self.now_ms)
        }

        fn handle_finish(&mut self) {
            if self
                .pending_finish_ms
                .is_some_and(|finish| finish <= self.now_ms)
            {
                let count = self.buffer.len();
                self.buffer.clear();
                self.ctl.trace_drain(count);
                self.ctl.finish_resize();
                self.pending_finish_ms = None;
            }
        }

        fn issue(&mut self, next: Option<Bounds>) -> bool {
            let Some(bounds) = next else {
                return false;
            };
            let target = snap_origin(bounds, self.setup.window);
            self.requested_origins.push(target);
            // Rex applies at t_a = now; ResizeFinished reaches the pane at
            // t_r = t_a + ack_delay.
            self.actual = target;
            self.actual_origins.push(target);
            self.pending_finish_ms = Some(self.now_ms + self.config.ack_delay_ms);
            true
        }

        fn produce(&mut self, cursor: (i64, i64)) {
            self.now_ms += SIM_EVENT_MS;
            self.handle_finish();
            let pane_col = cursor.0 - self.actual.0 - self.setup.chrome.0;
            let pane_row = cursor.1 - self.actual.1 - self.setup.chrome.1;
            let pane_row = match self.setup.edge {
                EdgeMode::Clamp => pane_row.max(0),
                EdgeMode::Drop if pane_row < 0 => return,
                EdgeMode::Drop => pane_row,
            };
            assert!(pane_col >= 0, "negative pane col");
            self.buffer
                .push_back((pane_col as usize, pane_row as usize));
            while self.buffer.len() > self.config.backlog {
                let (col, row) = self.buffer.pop_front().unwrap();
                let next = self.ctl.drag_move(col, row, self.now());
                if self.issue(next) {
                    // Remaining buffered events were produced before this
                    // move applied; they stay buffered and drain at t_r.
                    break;
                }
            }
        }

        fn settle(&mut self) {
            loop {
                if let Some(finish) = self.pending_finish_ms {
                    self.now_ms = self.now_ms.max(finish);
                    let count = self.buffer.len();
                    self.buffer.clear();
                    self.ctl.trace_drain(count);
                    self.ctl.finish_resize();
                    self.pending_finish_ms = None;
                    continue;
                }
                let Some((col, row)) = self.buffer.pop_front() else {
                    break;
                };
                let next = self.ctl.drag_move(col, row, self.now());
                self.issue(next);
            }
        }
    }

    fn hold_last(mut path: Vec<(i64, i64)>, repeats: usize) -> Vec<(i64, i64)> {
        if let Some(&last) = path.last() {
            path.extend(std::iter::repeat_n(last, repeats));
        }
        path
    }

    #[test]
    fn drag_simulator_is_monotonic_and_lands_under_cursor() {
        let window = (168, 50);
        let layer = (80, 20);
        let origin = (20, 10);
        let grab = (30usize, 1usize);
        for chrome in [(0i64, 0i64), (1, 1)] {
            let base = (
                origin.0 + chrome.0 + grab.0 as i64,
                origin.1 + chrome.1 + grab.1 as i64,
            );
            // Top-edge pushes are event-driven and one move is in flight at a
            // time, so hold the pointer at the final cell long enough for the
            // layer to settle under it.
            let mut up: Vec<(i64, i64)> = (1..=8).map(|i| (base.0, base.1 - i)).collect();
            let up_end = *up.last().unwrap();
            up.extend(std::iter::repeat_n(up_end, 120));
            let paths: Vec<(&str, Vec<(i64, i64)>)> = vec![
                (
                    "right",
                    hold_last((1..=20).map(|i| (base.0 + i, base.1)).collect(), 200),
                ),
                (
                    "left",
                    hold_last((1..=20).map(|i| (base.0 - i, base.1)).collect(), 200),
                ),
                (
                    "down",
                    hold_last((1..=8).map(|i| (base.0, base.1 + i)).collect(), 200),
                ),
                ("up", up),
                (
                    "diagonal",
                    hold_last((1..=8).map(|i| (base.0 + i, base.1 + i)).collect(), 200),
                ),
                (
                    "fast_flick",
                    hold_last((1..=12).map(|i| (base.0 + 2 * i, base.1)).collect(), 200),
                ),
            ];
            for (name, path) in &paths {
                for config in sim_configs() {
                    let setup = sim_setup(window, layer, origin, grab, chrome);
                    let result = simulate_drag(setup, config, path);
                    let last = *path.last().unwrap();
                    let travel = (last.0 - base.0, last.1 - base.1);
                    let max_col = window.0 as i64 - layer.0 as i64;
                    let max_row = window.1 as i64 - layer.1 as i64;
                    let expected = (
                        (origin.0 + travel.0).clamp(0, max_col),
                        (origin.1 + travel.1).clamp(0, max_row),
                    );
                    assert_eq!(
                        result.final_origin, expected,
                        "path={name} chrome={chrome:?} config={config:?}"
                    );
                    let dir_col = travel.0.signum();
                    let dir_row = travel.1.signum();
                    for origins in [&result.actual_origins, &result.requested_origins] {
                        for pair in origins.windows(2) {
                            assert!(
                                (pair[1].0 - pair[0].0) * dir_col >= 0,
                                "x reversed on {name} chrome={chrome:?} config={config:?}: {origins:?}"
                            );
                            assert!(
                                (pair[1].1 - pair[0].1) * dir_row >= 0,
                                "y reversed on {name} chrome={chrome:?} config={config:?}: {origins:?}"
                            );
                        }
                    }
                    if travel.0 == 0 {
                        assert!(
                            result.actual_origins.iter().all(|o| o.0 == origin.0),
                            "vertical-only path moved x on {name} chrome={chrome:?} config={config:?}"
                        );
                    }
                    if travel.1 == 0 {
                        assert!(
                            result.actual_origins.iter().all(|o| o.1 == origin.1),
                            "horizontal-only path moved y on {name} chrome={chrome:?} config={config:?}"
                        );
                    }
                    assert_eq!(
                        snap_origin(result.final_bounds, window),
                        expected,
                        "controller bounds disagree on {name} chrome={chrome:?} config={config:?}"
                    );
                }
            }
        }
    }

    fn assert_monotonic_up_and_in_bounds(
        result: &SimResult,
        window: (usize, usize),
        layer: (usize, usize),
        label: &str,
    ) {
        let max_col = window.0 as i64 - layer.0 as i64;
        for origins in [&result.actual_origins, &result.requested_origins] {
            for pair in origins.windows(2) {
                assert!(
                    pair[1].0 <= pair[0].0 && pair[1].1 <= pair[0].1,
                    "not moving up/left monotonically on {label}: {origins:?}"
                );
            }
            for &(col, row) in origins {
                assert!(
                    (0..=max_col).contains(&col) && row >= 0,
                    "origin out of window on {label}: col={col} row={row}"
                );
            }
        }
    }

    #[test]
    fn one_cell_reversal_waits_for_confirmation() {
        let mut ctl = LayerController::new(DEFAULT_BOUNDS);
        ctl.set_pane_cells(50, 20);
        ctl.set_initial_layer(own_layer());
        let t0 = Instant::now();
        assert!(ctl.drag_start(10, 1, 50, 20));
        // Move right 5 cells.
        assert!(ctl.drag_move(15, 1, t0).is_some());
        ctl.finish_resize();
        let origin = (ctl.current_bounds[0] * 100.0).round() as i64;
        // One cell back left is ignored on the first event.
        assert!(
            ctl.drag_move(9, 1, t0 + Duration::from_millis(10))
                .is_none()
        );
        // The same target on a second event is confirmed.
        let confirmed = ctl
            .drag_move(9, 1, t0 + Duration::from_millis(20))
            .expect("confirmed reversal");
        assert!((confirmed[0] * 100.0).round() as i64 == origin - 1);
        ctl.finish_resize();
        // A two-cell reversal the other way applies immediately.
        let larger = ctl
            .drag_move(12, 1, t0 + Duration::from_millis(30))
            .expect("larger reversal");
        assert!((larger[0] * 100.0).round() as i64 == origin + 1);
    }

    #[test]
    fn grab_on_padding_row_does_not_start_a_drag() {
        let mut ctl = LayerController::new(DEFAULT_BOUNDS);
        ctl.set_initial_layer(own_layer());
        assert!(!ctl.drag_start(10, 0, 50, 20));
        assert!(ctl.drag_move(20, 1, Instant::now()).is_none());
    }

    #[test]
    fn title_row_horizontal_and_vertical_drags_keep_the_other_axis_fixed() {
        let window = (168, 50);
        let layer = (80, 20);
        let origin = (20, 10);
        let grab = (30usize, 1usize);
        for chrome in [(0i64, 0i64), (1, 1)] {
            let base = (
                origin.0 + chrome.0 + grab.0 as i64,
                origin.1 + chrome.1 + grab.1 as i64,
            );
            for config in sim_configs() {
                let path = hold_last((1..=20).map(|i| (base.0 + i, base.1)).collect(), 200);
                let result = simulate_drag(
                    sim_setup(window, layer, origin, grab, chrome),
                    config,
                    &path,
                );
                assert!(
                    result.actual_origins.iter().all(|o| o.1 == origin.1),
                    "horizontal title drag changed y: chrome={chrome:?} config={config:?} {:?}",
                    result.actual_origins
                );
                assert!(
                    result.requested_origins.iter().all(|o| o.1 == origin.1),
                    "horizontal title drag requested y change: chrome={chrome:?} config={config:?}"
                );

                let path = hold_last((1..=8).map(|i| (base.0, base.1 + i)).collect(), 200);
                let result = simulate_drag(
                    sim_setup(window, layer, origin, grab, chrome),
                    config,
                    &path,
                );
                assert!(
                    result.actual_origins.iter().all(|o| o.0 == origin.0),
                    "vertical title drag changed x: chrome={chrome:?} config={config:?} {:?}",
                    result.actual_origins
                );
                assert!(
                    result.requested_origins.iter().all(|o| o.0 == origin.0),
                    "vertical title drag requested x change: chrome={chrome:?} config={config:?}"
                );
            }
        }
    }

    fn axis_reversals(points: &[(i64, i64)], axis: usize) -> usize {
        let mut last_dir = 0i64;
        let mut reversals = 0usize;
        for pair in points.windows(2) {
            let delta = if axis == 0 {
                pair[1].0 - pair[0].0
            } else {
                pair[1].1 - pair[0].1
            };
            if delta != 0 {
                let dir = delta.signum();
                if last_dir != 0 && dir != last_dir {
                    reversals += 1;
                }
                last_dir = dir;
            }
        }
        reversals
    }

    #[test]
    fn slow_drag_right_then_down_has_no_reversals() {
        let window = (168, 50);
        let layer = (80, 20);
        let origin = (20, 10);
        let grab = (30usize, 1usize);
        for chrome in [(0i64, 0i64), (1, 1)] {
            let base = (
                origin.0 + chrome.0 + grab.0 as i64,
                origin.1 + chrome.1 + grab.1 as i64,
            );
            let mut path: Vec<(i64, i64)> = (1..=20).map(|i| (base.0 + i, base.1)).collect();
            path.extend((1..=10).map(|i| (base.0 + 20, base.1 + i)));
            let path = hold_last(path, 200);
            for config in sim_configs() {
                let result = simulate_drag(
                    sim_setup(window, layer, origin, grab, chrome),
                    config,
                    &path,
                );
                assert_eq!(
                    result.final_origin,
                    (origin.0 + 20, origin.1 + 10),
                    "final origin chrome={chrome:?} config={config:?}"
                );
                assert_eq!(
                    axis_reversals(&result.actual_origins, 0),
                    0,
                    "x reversed chrome={chrome:?} config={config:?}: {:?}",
                    result.actual_origins
                );
                assert_eq!(
                    axis_reversals(&result.actual_origins, 1),
                    0,
                    "y reversed chrome={chrome:?} config={config:?}: {:?}",
                    result.actual_origins
                );
                assert_eq!(
                    axis_reversals(&result.requested_origins, 0),
                    0,
                    "requested x reversed chrome={chrome:?} config={config:?}"
                );
                assert_eq!(
                    axis_reversals(&result.requested_origins, 1),
                    0,
                    "requested y reversed chrome={chrome:?} config={config:?}"
                );
            }
        }
    }

    #[test]
    fn old_frame_event_at_landing_does_not_jump_the_target_back() {
        // Trace excerpt from the real trackpad:
        //   land origin=29 (request 25→29 done)
        //   ev drag 47 1  ← still the old frame (origin 25)
        //   ev drag 43 1  ← pane col dropped by 4 = landed delta (new frame)
        // The old candidate heuristic used previous:25 for 43 and jumped the
        // target back 4 cells. Dropping in-flight motion and draining the
        // buffered event leaves only the landed origin: 29 + 43 - 39 = 33.
        let window = (172usize, 50usize);
        let layer = (100usize, 40usize);
        let origin = (25i64, 4i64);
        let bounds = [
            origin.0 as f64 / window.0 as f64,
            origin.1 as f64 / window.1 as f64,
            layer.0 as f64 / window.0 as f64,
            layer.1 as f64 / window.1 as f64,
        ];
        let tmp = tempfile::tempdir().unwrap();
        let trace_path = tmp.path().join("drag-trace.tsv");
        let mut ctl =
            LayerController::with_trace(bounds, Some(DragTrace::open(&trace_path).unwrap()));
        ctl.set_pane_cells(layer.0, layer.1);
        ctl.set_initial_layer(OwnLayer {
            window_id: "window:w".into(),
            layer_id: "layer:l".into(),
            bounds,
            state: LayerState::Normal,
        });
        let t0 = Instant::now();
        assert!(ctl.drag_start(39, 1, layer.0, layer.1));
        // Request 25 -> 29.
        let first = ctl.drag_move(43, 1, t0).expect("request 25->29");
        assert_eq!(snap_origin(first, window), (29, 4));
        // Old-frame events still buffered while the move is in flight.
        assert!(ctl.drag_move(47, 1, t0).is_none());
        assert!(ctl.drag_move(43, 1, t0).is_none());
        ctl.trace_drain(2);
        ctl.finish_resize();
        // Post-drain new-frame event 43 resolves against landed origin 29.
        let second = ctl
            .drag_move(43, 1, t0 + Duration::from_millis(7))
            .expect("post-drain motion");
        assert_eq!(
            snap_origin(second, window),
            (33, 4),
            "must not jump back to 29 using the previous origin"
        );
        ctl.finish_resize();
        // The next new-frame event 42 (landed origin 33) moves to 36, not
        // back to 32 through previous:29.
        let third = ctl
            .drag_move(42, 1, t0 + Duration::from_millis(14))
            .expect("next motion");
        assert_eq!(snap_origin(third, window), (36, 4));
        ctl.finish_resize();
        ctl.drag_end("release");

        let text = std::fs::read_to_string(&trace_path).unwrap();
        assert!(text.contains("\tdrain\tcount=2"), "{text}");
        assert!(text.contains("\torigin=29,4"), "{text}");
        assert!(text.contains("\torigin=33,4"), "{text}");
        assert!(!text.contains("candidates="), "{text}");
    }

    #[test]
    fn drag_simulator_pushes_up_at_the_top_edge() {
        let window = (168, 50);
        let layer = (80, 20);
        let origin = (20, 10);
        let max_col = window.0 as i64 - layer.0 as i64;
        for edge in [EdgeMode::Clamp, EdgeMode::Drop] {
            for chrome in [(0i64, 0i64), (1, 1)] {
                for config in sim_configs() {
                    let label = format!("edge={edge:?} chrome={chrome:?} config={config:?}");
                    let grab = (30usize, 1usize);
                    let base = (
                        origin.0 + chrome.0 + grab.0 as i64,
                        origin.1 + chrome.1 + grab.1 as i64,
                    );

                    // Straight up to the window top from the title row. Clamp
                    // mode reports row 0 while above; Drop mode stops reporting.
                    let mut path: Vec<(i64, i64)> =
                        (1..=15).map(|i| (base.0, base.1 - i)).collect();
                    let top = *path.last().unwrap();
                    path.extend(std::iter::repeat_n(top, 140));
                    let setup = SimSetup {
                        edge,
                        ..sim_setup(window, layer, origin, grab, chrome)
                    };
                    let result = simulate_drag(setup, config, &path);
                    if edge == EdgeMode::Clamp {
                        assert_eq!(result.final_origin, (origin.0, 0), "to top {label}");
                    } else {
                        assert!(
                            result.final_origin.1 >= 0 && result.final_origin.1 < origin.1,
                            "drop did not move up cleanly on {label}: {:?}",
                            result.final_origin
                        );
                    }
                    for &(_, row) in result
                        .actual_origins
                        .iter()
                        .chain(result.requested_origins.iter())
                    {
                        assert!(row >= 0, "overshot top on {label}: {row}");
                    }
                    assert_monotonic_up_and_in_bounds(&result, window, layer, &label);
                    assert_eq!(
                        snap_origin(result.final_bounds, window),
                        result.final_origin,
                        "bounds disagree on to top {label}"
                    );

                    // Up past the top edge, then back inside to the original
                    // grab position: the layer reaches the target and stops
                    // there, with no overshoot past the top or below origin.
                    let mut path: Vec<(i64, i64)> =
                        (1..=15).map(|i| (base.0, base.1 - i)).collect();
                    path.extend((1..=15).map(|i| (base.0, base.1 - 15 + i)));
                    let back_inside = *path.last().unwrap();
                    path.extend(std::iter::repeat_n(back_inside, 140));
                    let setup = SimSetup {
                        edge,
                        ..sim_setup(window, layer, origin, grab, chrome)
                    };
                    let result = simulate_drag(setup, config, &path);
                    assert_eq!(
                        result.final_origin,
                        (origin.0, origin.1),
                        "back inside {label}"
                    );
                    for &(_, row) in result
                        .actual_origins
                        .iter()
                        .chain(result.requested_origins.iter())
                    {
                        assert!(
                            (0..=origin.1).contains(&row),
                            "overshoot on {label}: row={row} origins={:?}",
                            result.actual_origins
                        );
                    }
                    assert_eq!(
                        snap_origin(result.final_bounds, window),
                        result.final_origin,
                        "bounds disagree on back inside {label}"
                    );

                    // Up-left diagonal: horizontal tracking continues from
                    // the absolute model while the top edge pushes up.
                    let mut path: Vec<(i64, i64)> =
                        (1..=15).map(|i| (base.0 - i, base.1 - i)).collect();
                    let end = *path.last().unwrap();
                    path.extend(std::iter::repeat_n(end, 140));
                    let setup = SimSetup {
                        edge,
                        ..sim_setup(window, layer, origin, grab, chrome)
                    };
                    let result = simulate_drag(setup, config, &path);
                    let travel_left = 15;
                    if edge == EdgeMode::Clamp {
                        assert_eq!(result.final_origin.1, 0, "diagonal {label}");
                        assert_eq!(
                            result.final_origin.0,
                            (origin.0 - travel_left).clamp(0, max_col),
                            "diagonal x {label}"
                        );
                    } else {
                        assert!(
                            result.final_origin.0 < origin.0,
                            "diagonal dropped-edge x should still move left: {label}"
                        );
                        assert!(
                            result.final_origin.0 >= origin.0 - travel_left,
                            "diagonal x exceeded travel: {label}"
                        );
                    }
                    assert_monotonic_up_and_in_bounds(&result, window, layer, &label);

                    // Up then release: the push stops at release instead of
                    // running to the window top.
                    let path = hold_last((1..=3).map(|i| (base.0, base.1 - i)).collect(), 200);
                    let setup = SimSetup {
                        edge,
                        release_after_path: true,
                        ..sim_setup(window, layer, origin, grab, chrome)
                    };
                    let result = simulate_drag(setup, config, &path);
                    assert_eq!(
                        result.requests_after_release, 0,
                        "push continued after release {label}"
                    );
                    assert_eq!(result.final_origin.0, origin.0, "release x {label}");
                    assert!(
                        result.final_origin.1 > 0 && result.final_origin.1 < origin.1,
                        "release should stop before the top {label}: {:?}",
                        result.final_origin
                    );
                    assert!(
                        result.final_origin.1 >= origin.1 - 3,
                        "release moved further than travel {label}: {:?}",
                        result.final_origin
                    );
                    assert_monotonic_up_and_in_bounds(&result, window, layer, &label);
                }
            }
        }
    }

    #[test]
    fn edge_push_caps_consecutive_row_zero_events() {
        let window = (168, 1000);
        let layer = (80, 20);
        let origin = (20, 500);
        let bounds = [
            origin.0 as f64 / window.0 as f64,
            origin.1 as f64 / window.1 as f64,
            layer.0 as f64 / window.0 as f64,
            layer.1 as f64 / window.1 as f64,
        ];
        let mut ctl = LayerController::new(bounds);
        ctl.set_pane_cells(layer.0, layer.1);
        ctl.set_initial_layer(OwnLayer {
            window_id: "window:w".into(),
            layer_id: "layer:l".into(),
            bounds,
            state: LayerState::Normal,
        });
        assert!(ctl.drag_start(30, 1, layer.0, layer.1));
        let now = Instant::now();
        let mut pushes = 0u32;
        for _ in 0..(MAX_EDGE_PUSH_STEPS + 20) {
            if ctl.drag_move(30, 0, now).is_some() {
                pushes += 1;
            }
            ctl.finish_resize();
        }
        assert_eq!(pushes, MAX_EDGE_PUSH_STEPS);
        assert!(!ctl.resize_in_flight());
        let row = (ctl.current_bounds[1] * window.1 as f64).round() as i64;
        assert_eq!(row, origin.1 - MAX_EDGE_PUSH_STEPS as i64);
        assert!(row > 0, "cap should stop before the window top: {row}");
    }

    #[test]
    fn smooth_random_drags_never_reverse_more_than_the_pointer() {
        let window = (168, 50);
        let layer = (120, 30);
        let origin = (20, 10);
        let grab = (40usize, 1usize);
        for chrome in [(0i64, 0i64), (1, 1)] {
            for config in sim_configs() {
                let mut seed = 0x1234_5678_9abc_def0u64;
                for case in 0..40 {
                    let mut next = || {
                        seed = seed
                            .wrapping_mul(6364136223846793005)
                            .wrapping_add(1442695040888963407);
                        (seed >> 33) as i64
                    };
                    let base = (
                        origin.0 + chrome.0 + grab.0 as i64,
                        origin.1 + chrome.1 + grab.1 as i64,
                    );
                    let mut cursor = base;
                    let mut points = vec![cursor];
                    let mut dx = 0i64;
                    let mut dy = 0i64;
                    for _ in 0..60 {
                        let r = next() % 100;
                        if r < 8 {
                            dx = (next() % 3) - 1;
                            dy = (next() % 3) - 1;
                        } else if r < 14 {
                            dx = -dx;
                            dy = -dy;
                        }
                        if cursor.0 + dx < origin.0 + 5
                            || cursor.0 + dx > origin.0 + layer.0 as i64 - 5
                        {
                            dx = -dx;
                        }
                        if cursor.1 + dy < origin.1 + 3
                            || cursor.1 + dy > origin.1 + layer.1 as i64 - 3
                        {
                            dy = -dy;
                        }
                        cursor.0 += dx;
                        cursor.1 += dy;
                        points.push(cursor);
                    }
                    let last = *points.last().unwrap();
                    let travel = (last.0 - base.0, last.1 - base.1);
                    let max_col = window.0 as i64 - layer.0 as i64;
                    let max_row = window.1 as i64 - layer.1 as i64;
                    let expected = (
                        (origin.0 + travel.0).clamp(0, max_col),
                        (origin.1 + travel.1).clamp(0, max_row),
                    );
                    let path = hold_last(points[1..].to_vec(), 200);
                    let result = simulate_drag(
                        sim_setup(window, layer, origin, grab, chrome),
                        config,
                        &path,
                    );
                    assert_eq!(
                        result.final_origin, expected,
                        "case={case} chrome={chrome:?} config={config:?} points={points:?} origins={:?}",
                        result.actual_origins
                    );
                    for axis in 0..2 {
                        let pointer_rev = axis_reversals(&points, axis);
                        let actual_rev = axis_reversals(&result.actual_origins, axis);
                        let requested_rev = axis_reversals(&result.requested_origins, axis);
                        assert!(
                            actual_rev <= pointer_rev,
                            "case={case} axis={axis} actual reversals {actual_rev} > pointer {pointer_rev} chrome={chrome:?} config={config:?} points={points:?} origins={:?}",
                            result.actual_origins
                        );
                        assert!(
                            requested_rev <= pointer_rev,
                            "case={case} axis={axis} requested reversals {requested_rev} > pointer {pointer_rev} chrome={chrome:?} config={config:?}"
                        );
                    }
                }
            }
        }
    }
}
