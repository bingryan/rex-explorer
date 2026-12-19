//! Optional event-driven wakeups for the right-sidebar panel.
//!
//! Only the per-session leader panel runs the event watcher. Followers read
//! the leader's session snapshot and wake when its generation changes (polled
//! every 250ms), so N panels in one Rex session share one watcher and one
//! Rex poller. When the leader exits, a follower takes over the lock and
//! starts its own watcher; the old watcher's `Drop` kills its child.
//!
//! The stream is `rex events --all --json`: the panel lists every live
//! session, and `rex events --help` says `--session` follows only that one
//! session (including its blocks), while `--all` follows every server event.
//! A session-scoped watcher would miss title/status/layout changes in other
//! sessions. Client join/leave noise from `--all` is filtered out by
//! `is_relevant_event`; pure output/streaming events are ignored so redraws
//! neither churn nor feed back into a loop.
//!
//! This borrows Neovim's shape — an event source feeding one coalesced
//! redraw, with the timed fallback still alive if the source is unavailable.

use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use crate::mouse::PanelInput;

/// At most one wake per this interval. The panel's own redraw takes longer
/// than this in the normal case, and events arriving inside the window are
/// covered by the redraw the first one triggered (the timed tick remains
/// the safety net).
const MIN_WAKE_INTERVAL: Duration = Duration::from_millis(120);

/// A running `rex events --all --json` child. Dropping it kills and reaps
/// the child; the reader thread exits when the pipe closes.
pub struct RexEvents {
    stop: Arc<AtomicBool>,
    child: Option<Child>,
}

impl RexEvents {
    /// Start following the server's event stream for the per-session leader
    /// and send [`PanelInput::Wake`] to `sink` for each relevant event.
    /// Returns `None` when Rex cannot be spawned, in which case the panel
    /// simply keeps its timed refresh.
    pub fn spawn(rex: &str, sink: mpsc::Sender<PanelInput>) -> Option<Self> {
        // The panel lists every live session, so follow the whole server.
        // Client join/leave noise from our own `rex` CLI calls is filtered
        // out by `is_relevant_event`; only structural/state events wake it.
        let mut child = Command::new(rex)
            .args(["--autostart=false", "events", "--all", "--json"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let stdout = child.stdout.take()?;
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = stop.clone();
        std::thread::spawn(move || {
            let reader = BufReader::new(stdout);
            let mut last_wake: Option<Instant> = None;
            for line in reader.lines() {
                if thread_stop.load(Ordering::Relaxed) {
                    break;
                }
                let Ok(line) = line else { break };
                if !is_relevant_event(&line) {
                    continue;
                }
                let now = Instant::now();
                if let Some(previous) = last_wake
                    && now.duration_since(previous) < MIN_WAKE_INTERVAL
                {
                    continue;
                }
                last_wake = Some(now);
                if sink.send(PanelInput::Wake).is_err() {
                    break;
                }
            }
        });
        Some(Self {
            stop,
            child: Some(child),
        })
    }
}

impl Drop for RexEvents {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// Owns the per-session watcher process. The leader starts it once; losing
/// leadership drops it (and its child), and a later takeover starts a fresh
/// one. A failed spawn is not retried every frame for the same leader term.
pub(crate) struct EventWatch<W> {
    running: Option<W>,
    attempted: bool,
}

impl<W> EventWatch<W> {
    pub(crate) fn new() -> Self {
        Self {
            running: None,
            attempted: false,
        }
    }

    pub(crate) fn sync(&mut self, should_run: bool, spawn: impl FnOnce() -> Option<W>) {
        if !should_run {
            self.running = None;
            self.attempted = false;
            return;
        }
        if !self.attempted {
            self.attempted = true;
            self.running = spawn();
        }
    }

    #[cfg(test)]
    pub(crate) fn is_running(&self) -> bool {
        self.running.is_some()
    }
}

impl<W> Default for EventWatch<W> {
    fn default() -> Self {
        Self::new()
    }
}

/// Whether one event line should trigger a panel refresh. The stream is
/// JSON per line; an event type touching sessions, windows, blocks, titles,
/// status, processes, working directories or layout matters. Pure output
/// streaming events do not.
pub(crate) fn is_relevant_event(line: &str) -> bool {
    let line = line.trim();
    if line.is_empty() {
        return false;
    }
    let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
        return false;
    };
    let top = value.get("type").and_then(|v| v.as_str()).unwrap_or("");
    // Session events arrive wrapped: `{type:"session_event", payload:{event:
    // {...}}}`. Block events are wrapped one more time and carry the real
    // name in `payload.name` (`process_changed`, ...). Unwrap before
    // matching so client join/leave noise never looks like a session event.
    let raw_kind = match top {
        "session_event" => {
            let Some(inner) = value.pointer("/payload/event") else {
                return false;
            };
            let inner_type = inner.get("type").and_then(|v| v.as_str()).unwrap_or("");
            if inner_type == "block_event" {
                inner
                    .pointer("/payload/name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
            } else {
                inner_type
            }
        }
        "block_event" => value
            .pointer("/payload/name")
            .and_then(|v| v.as_str())
            .unwrap_or(""),
        other => other,
    };
    let kind = raw_kind.to_ascii_lowercase();
    if kind.is_empty() {
        return false;
    }
    if kind.contains("output")
        || kind.contains("scrollback")
        || kind.contains("stream")
        || kind.contains("data")
    {
        return false;
    }
    const RELEVANT: &[&str] = &[
        "session", "window", "tab", "block", "title", "status", "process", "pwd", "layout",
        "focus", "rename", "create", "close", "remove", "attach", "detach", "exit", "start",
    ];
    RELEVANT.iter().any(|needle| kind.contains(needle))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relevant_session_events_wake_the_panel() {
        assert!(is_relevant_event(r#"{"type":"title_changed","title":"x"}"#));
        assert!(is_relevant_event(r#"{"type":"program_status_changed"}"#));
        assert!(is_relevant_event(r#"{"type":"window_created"}"#));
        assert!(is_relevant_event(r#"{"type":"session_removed"}"#));
        assert!(is_relevant_event(
            r#"{"type":"session_created","payload":{"session":{"session_id":"session:x"}}}"#
        ));
        assert!(is_relevant_event(
            r#"{"type":"session_event","payload":{"event":{"type":"block_event","payload":{"name":"process_changed","payload":{}}}}}"#
        ));
        assert!(is_relevant_event(
            r#"{"type":"session_event","payload":{"event":{"type":"block_event","payload":{"name":"title_changed","payload":{}}}}}"#
        ));
        // The real envelope `rex window focus` emits for a tab switch.
        assert!(is_relevant_event(
            r#"{"type":"session_event","payload":{"session_id":"session:x","event":{"type":"active_window_changed","payload":{"window_id":"window:y"}}}}"#
        ));
    }

    #[test]
    fn pure_output_and_malformed_lines_do_not_wake_the_panel() {
        assert!(!is_relevant_event(r#"{"type":"block_output","data":"hi"}"#));
        assert!(!is_relevant_event(r#"{"type":"terminal_scrollback"}"#));
        assert!(!is_relevant_event(r#"{"type":"custom_stream"}"#));
        // Every `rex` CLI invocation connects and disconnects a client; that
        // noise must never feed the panel's own redraws back into a loop.
        assert!(!is_relevant_event(
            r#"{"type":"session_event","payload":{"event":{"type":"client_connected","payload":{}}}}"#
        ));
        assert!(!is_relevant_event(
            r#"{"type":"session_event","payload":{"event":{"type":"client_disconnected","payload":{}}}}"#
        ));
        assert!(!is_relevant_event(
            r#"{"type":"client_joined","payload":{"client":{}}}"#
        ));
        assert!(!is_relevant_event(
            r#"{"type":"session_event","payload":{"event":{"type":"block_event","payload":{"name":"output","payload":{}}}}}"#
        ));
        assert!(!is_relevant_event("not json"));
        assert!(!is_relevant_event(""));
        assert!(!is_relevant_event("{}"));
    }

    #[test]
    fn a_missing_rex_binary_degrades_to_no_watcher() {
        let (tx, _rx) = mpsc::channel();
        assert!(RexEvents::spawn("/definitely/not/a/rex", tx).is_none());
    }

    #[test]
    fn event_watch_starts_only_for_leader_and_restarts_after_takeover() {
        let mut watch: EventWatch<u32> = EventWatch::new();
        let mut spawns = 0;
        watch.sync(false, || {
            spawns += 1;
            Some(1)
        });
        assert_eq!(spawns, 0);
        assert!(!watch.is_running());

        watch.sync(true, || {
            spawns += 1;
            Some(1)
        });
        assert_eq!(spawns, 1);
        assert!(watch.is_running());
        watch.sync(true, || {
            spawns += 1;
            Some(2)
        });
        assert_eq!(spawns, 1, "the same leader term keeps one watcher");

        watch.sync(false, || {
            spawns += 1;
            Some(3)
        });
        assert!(!watch.is_running());
        assert_eq!(spawns, 1, "losing leadership only drops the watcher");
        watch.sync(true, || {
            spawns += 1;
            Some(4)
        });
        assert_eq!(spawns, 2, "a takeover starts a fresh watcher");
        assert!(watch.is_running());

        let mut failed: EventWatch<u32> = EventWatch::new();
        let mut attempts = 0;
        failed.sync(true, || {
            attempts += 1;
            None
        });
        assert_eq!(attempts, 1);
        assert!(!failed.is_running());
        failed.sync(true, || {
            attempts += 1;
            Some(1)
        });
        assert_eq!(attempts, 1, "a failed spawn is not retried every frame");
        failed.sync(false, || unreachable!());
        failed.sync(true, || {
            attempts += 1;
            Some(1)
        });
        assert_eq!(attempts, 2);
    }
}
