//! Floating-layer self-management for the Git workspace pane (design §5).
//!
//! The pane finds its own layer by `$REX_BLOCK` in `session.view`, drags by
//! its title row, minimizes/maximizes/closes through the Rex API, persists
//! bounds after a 500 ms quiet period, and listens to one session event stream
//! instead of polling `session.view`.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

/// The block label the workspace layer carries.
pub const WORKSPACE_LABEL: &str = "rex-explorer git";
/// Default bounds when no preference has been saved.
pub const DEFAULT_BOUNDS: Bounds = [0.14, 0.08, 0.58, 0.80];
/// Maximized bounds toggled by the title-bar button.
pub const MAXIMIZED_BOUNDS: Bounds = [0.02, 0.03, 0.96, 0.94];
/// Quiet period before saving bounds.
pub const SAVE_DEBOUNCE: Duration = Duration::from_millis(500);

pub type Bounds = [f64; 4];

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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayerEvent {
    SessionViewChanged,
    BlockClosed,
    ResizeFinished,
    StreamEnded,
}

pub trait LayerEventStream {}

/// One Rex call handed to the pane's layer worker thread.
#[derive(Debug, Clone)]
pub enum LayerJob {
    ReadView,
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

fn approx_bounds(a: Bounds, b: Bounds) -> bool {
    a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-9)
}

#[derive(Debug, Clone, Copy)]
struct DragState {
    grab_x: f64,
    grab_y: f64,
    window_cols: f64,
    window_rows: f64,
}

#[derive(Debug, Default)]
pub struct LayerController {
    pub layer: Option<OwnLayer>,
    pub saved_bounds: Bounds,
    pub current_bounds: Bounds,
    pub maximized: bool,
    drag: Option<DragState>,
    resize_in_flight: bool,
    inflight_delta: (f64, f64),
    pending_move: Option<(f64, f64, Instant)>,
    pending_save: Option<(Bounds, Instant)>,
}

impl LayerController {
    pub fn new(saved_bounds: Bounds) -> Self {
        let saved_bounds = clamp_bounds(saved_bounds);
        Self {
            layer: None,
            saved_bounds,
            current_bounds: saved_bounds,
            maximized: false,
            drag: None,
            resize_in_flight: false,
            inflight_delta: (0.0, 0.0),
            pending_move: None,
            pending_save: None,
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
        self.drag = None;
        self.resize_in_flight = false;
        self.inflight_delta = (0.0, 0.0);
        self.pending_move = None;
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

    /// Re-read of the layer after a `session_view_changed` event.
    pub fn on_view_changed(&mut self, own: Option<OwnLayer>, now: Instant) {
        let Some(new) = own else {
            self.layer = None;
            self.drag = None;
            self.resize_in_flight = false;
            self.inflight_delta = (0.0, 0.0);
            self.pending_move = None;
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

    /// Start a drag from the title row (or its top padding row) at `(x, y)`.
    /// `pane_cols`/`pane_rows` are the pane's own terminal size.
    pub fn drag_start(&mut self, x: usize, y: usize, pane_cols: usize, pane_rows: usize) -> bool {
        let Some(layer) = &self.layer else {
            return false;
        };
        if layer.state != LayerState::Normal {
            return false;
        }
        if self.maximized {
            self.maximized = false;
        }
        let bounds = self.current_bounds;
        let window_cols = (pane_cols as f64 / bounds[2]).max(1.0);
        let window_rows = (pane_rows as f64 / bounds[3]).max(1.0);
        self.drag = Some(DragState {
            grab_x: x as f64,
            grab_y: y as f64,
            window_cols,
            window_rows,
        });
        self.pending_move = None;
        true
    }

    pub fn drag_cancel(&mut self) {
        self.drag = None;
        self.pending_move = None;
    }

    /// Apply a drag motion. The pane coordinates move with the layer, so
    /// each landed move shifts them back toward `grab_x`/`grab_y`; the new
    /// bounds are therefore `current_bounds + (x - grab_x, y - grab_y)`
    /// cells. While a previous `resize_layer` is in flight the latest target
    /// is remembered and coalesced to one pending move, replayed on
    /// `finish_resize` (design §3.1 constraint 3).
    pub fn drag_move(&mut self, x: usize, y: usize, now: Instant) -> Option<Bounds> {
        self.drag?;
        if self.resize_in_flight {
            self.pending_move = Some((x as f64, y as f64, now));
            return None;
        }
        self.begin_move(x as f64, y as f64, now)
    }

    fn begin_move(&mut self, x: f64, y: f64, now: Instant) -> Option<Bounds> {
        let drag = self.drag?;
        let dx = x - drag.grab_x;
        let dy = y - drag.grab_y;
        let current = self.current_bounds;
        let next = clamp_bounds([
            current[0] + dx / drag.window_cols,
            current[1] + dy / drag.window_rows,
            current[2],
            current[3],
        ]);
        if approx_bounds(next, current) {
            return None;
        }
        self.resize_in_flight = true;
        self.inflight_delta = (
            (next[0] - current[0]) * drag.window_cols,
            (next[1] - current[1]) * drag.window_rows,
        );
        self.current_bounds = next;
        self.maximized = false;
        self.saved_bounds = next;
        self.pending_save = Some((next, now));
        Some(next)
    }

    /// A resize landed. Replay the latest coalesced motion, if any. Its
    /// coordinates were captured before the layer moved, so shift them by
    /// the landed delta to get the cursor's current pane position.
    pub fn finish_resize(&mut self) -> Option<Bounds> {
        self.resize_in_flight = false;
        let delta = std::mem::replace(&mut self.inflight_delta, (0.0, 0.0));
        let (x, y, now) = self.pending_move.take()?;
        self.drag?;
        self.begin_move(x - delta.0, y - delta.1, now)
    }

    pub fn resize_in_flight(&self) -> bool {
        self.resize_in_flight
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
        self.drag = None;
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
    use std::sync::Mutex;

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
    }

    impl FakeRex {
        fn new(view: Value) -> Self {
            Self {
                view,
                calls: Mutex::new(Vec::new()),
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

        fn resize_layer(&self, session_id: &str, layer_id: &str, bounds: Bounds) -> Result<()> {
            self.calls.lock().unwrap().push(Call::Resize {
                session: session_id.to_string(),
                layer: layer_id.to_string(),
                bounds,
            });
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
    fn drag_throttle_coalesces_and_replays_pending_move() {
        let mut ctl = LayerController::new(DEFAULT_BOUNDS);
        ctl.set_initial_layer(own_layer());
        // bounds w=0.5 over a 50-col pane -> a 100-col window.
        assert!(ctl.drag_start(10, 1, 50, 20));
        let t0 = Instant::now();
        let first = ctl.drag_move(20, 1, t0).expect("first motion");
        assert!((first[0] - 0.3).abs() < 1e-9, "moved 10/100: {first:?}");
        assert!(ctl.resize_in_flight());
        // Motion while in flight is remembered, not dropped.
        assert!(
            ctl.drag_move(25, 1, t0).is_none(),
            "no resize while in flight"
        );
        assert!(
            ctl.drag_move(30, 1, t0).is_none(),
            "latest target coalesces"
        );
        // The first move landed: the pane shifted right 10 cells, so the
        // cursor that was reported at pane x=30 is now at pane x=20, which
        // is 10 cells right of the fixed grab point -> another +0.1.
        let second = ctl.finish_resize().expect("pending move replays");
        assert!(
            (second[0] - 0.4).abs() < 1e-9,
            "layer ends under the cursor, no snap-back: {second:?}"
        );
        assert!(ctl.resize_in_flight());
        assert!(ctl.finish_resize().is_none());
        // After the move lands the pane coordinates sit near the grab point;
        // further motion continues from the current bounds.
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
        assert!(ctl.drag_start(10, 1, 50, 20));
        let far_left = ctl.drag_move(0, 0, t0).expect("move");
        assert!(far_left[0] >= 0.0 && far_left[1] >= 0.0, "{far_left:?}");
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
}
