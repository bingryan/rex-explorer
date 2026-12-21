//! Shared bounded runner for `rex do --json …` dialog actions.
//!
//! Used by the Git workspace pane and the sidebar's native context menus.
//! Every call runs the Rex CLI in its own process group, caps its lifetime,
//! kills the whole group on timeout, and returns `None`/an error instead of
//! hanging the caller when the app never answers.

use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::spawn::spawn_with_txtbsy_retry;

/// Maximum wait for one `rex do` dialog call (the user may take a while).
pub(crate) const DIALOG_TIMEOUT: Duration = Duration::from_secs(5 * 60);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RexDoError {
    Spawn(String),
    Timeout,
    Status {
        status: String,
        stderr: String,
        stdout: String,
    },
    BadJson(String),
    MissingAction(String),
}

impl RexDoError {
    pub(crate) fn is_missing_action(&self) -> bool {
        matches!(self, RexDoError::MissingAction(_))
    }
}

fn looks_like_missing_action(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("unknown action")
        || lower.contains("no such action")
        || lower.contains("no action named")
        || lower.contains("action not found")
        || lower.contains("not a registered action")
}

pub(crate) fn read_pipe<R: Read + Send + 'static>(
    mut pipe: R,
    cap: usize,
) -> mpsc::Receiver<Vec<u8>> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut out = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            match pipe.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    let remaining = cap.saturating_sub(out.len());
                    if n > remaining {
                        out.extend_from_slice(&buf[..remaining]);
                    } else {
                        out.extend_from_slice(&buf[..n]);
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        let _ = tx.send(out);
    });
    rx
}

pub(crate) fn kill_dialog_child(child: &mut std::process::Child, pid: u32) {
    kill_process_group(pid as i32);
    let _ = child.kill();
    let _ = child.wait();
}

fn kill_process_group(pgid: i32) {
    #[cfg(unix)]
    unsafe {
        libc::kill(-pgid, libc::SIGKILL);
    }
    #[cfg(not(unix))]
    {
        let _ = pgid;
    }
}

/// Tracks the in-flight `rex do` child's process group so a pane can cancel
/// an open dialog on exit or signal without waiting for [`DIALOG_TIMEOUT`].
pub(crate) struct ActiveDialog {
    pgid: AtomicI32,
    cancelled: AtomicBool,
}

impl ActiveDialog {
    pub(crate) const fn new() -> Self {
        Self {
            pgid: AtomicI32::new(0),
            cancelled: AtomicBool::new(false),
        }
    }

    /// Clear prior cancellation so a new panel run can open dialogs.
    pub(crate) fn reset(&self) {
        self.pgid.store(0, Ordering::SeqCst);
        self.cancelled.store(false, Ordering::SeqCst);
    }

    /// Kill the active dialog process group and cancel future children.
    /// Async-signal-safe: atomic operations plus `kill(2)` only.
    pub(crate) fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        let pgid = self.pgid.swap(0, Ordering::SeqCst);
        if pgid > 0 {
            kill_process_group(pgid);
        }
    }

    /// Register a freshly spawned child; `false` means a cancel raced the
    /// spawn and the child's group was already killed.
    fn register(&self, pid: u32) -> bool {
        let pgid = pid as i32;
        self.pgid.store(pgid, Ordering::SeqCst);
        if self.cancelled.load(Ordering::SeqCst) {
            self.clear(pid);
            kill_process_group(pgid);
            return false;
        }
        true
    }

    fn clear(&self, pid: u32) {
        let _ = self
            .pgid
            .compare_exchange(pid as i32, 0, Ordering::SeqCst, Ordering::SeqCst);
    }
}

struct ActiveDialogGuard<'a> {
    tracker: &'a ActiveDialog,
    pid: u32,
}

impl Drop for ActiveDialogGuard<'_> {
    fn drop(&mut self) {
        self.tracker.clear(self.pid);
    }
}

/// Run `rex do --json --autostart=false -s <session> <action> --args <json>`
/// with a bounded timeout and return the parsed JSON result or a typed error.
pub(crate) fn rex_do_json_result_with_timeout(
    bin: &str,
    session: &str,
    action: &str,
    args: &Value,
    timeout: Duration,
) -> Result<Value, RexDoError> {
    rex_do_json_result_with_timeout_and_tracker(bin, session, action, args, timeout, None)
}

/// Like [`rex_do_json_result_with_timeout`], optionally registering the
/// child's process group with `tracker` so it can be killed on pane exit.
pub(crate) fn rex_do_json_result_with_timeout_and_tracker(
    bin: &str,
    session: &str,
    action: &str,
    args: &Value,
    timeout: Duration,
    tracker: Option<&ActiveDialog>,
) -> Result<Value, RexDoError> {
    let mut command = Command::new(bin);
    command
        .args([
            "do",
            "--json",
            "--autostart=false",
            "-s",
            session,
            action,
            "--args",
        ])
        .arg(args.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let mut child = spawn_with_txtbsy_retry(&mut command)
        .map_err(|error| RexDoError::Spawn(format!("failed to run `{bin}`: {error}")))?;
    let pid = child.id();
    if let Some(tracker) = tracker
        && !tracker.register(pid)
    {
        kill_dialog_child(&mut child, pid);
        return Err(RexDoError::Spawn("dialog cancelled".to_string()));
    }
    let _registration = tracker.map(|tracker| ActiveDialogGuard { tracker, pid });
    let stdout_rx = child.stdout.take().map(|pipe| read_pipe(pipe, 1024 * 1024));
    let stderr_rx = child.stderr.take().map(|pipe| read_pipe(pipe, 64 * 1024));
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() >= deadline => {
                kill_dialog_child(&mut child, pid);
                return Err(RexDoError::Timeout);
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(5)),
            Err(error) => {
                kill_dialog_child(&mut child, pid);
                return Err(RexDoError::Spawn(error.to_string()));
            }
        }
    };
    let remaining = deadline
        .saturating_duration_since(Instant::now())
        .max(Duration::from_millis(100));
    let stdout = stdout_rx
        .map(|rx| rx.recv_timeout(remaining).unwrap_or_default())
        .unwrap_or_default();
    let stderr = stderr_rx
        .map(|rx| rx.recv_timeout(remaining).unwrap_or_default())
        .unwrap_or_default();
    if !status.success() {
        let stdout = String::from_utf8_lossy(&stdout).trim().to_string();
        let stderr = String::from_utf8_lossy(&stderr).trim().to_string();
        let combined = match (stderr.is_empty(), stdout.is_empty()) {
            (false, false) => format!("{stderr}\n{stdout}"),
            (false, true) => stderr.clone(),
            (true, false) => stdout.clone(),
            (true, true) => String::new(),
        };
        if looks_like_missing_action(&combined) {
            return Err(RexDoError::MissingAction(combined));
        }
        return Err(RexDoError::Status {
            status: status.to_string(),
            stderr,
            stdout,
        });
    }
    serde_json::from_slice::<Value>(&stdout).map_err(|error| RexDoError::BadJson(error.to_string()))
}

/// Run one `rex do` dialog call and parse its JSON result. Any failure or
/// timeout is `None` (treated as "no").
pub(crate) fn rex_do_json_with_timeout(
    bin: &str,
    session: &str,
    action: &str,
    args: &Value,
    timeout: Duration,
) -> Option<Value> {
    rex_do_json_result_with_timeout(bin, session, action, args, timeout).ok()
}

/// Run `rex do --json --autostart=false -s <session> <action> --args <json>`
/// and parse its JSON result. Bounded by [`DIALOG_TIMEOUT`] with a
/// process-group kill; any failure or timeout is `None` (treated as "no").
pub(crate) fn rex_do_json(bin: &str, session: &str, action: &str, args: &Value) -> Option<Value> {
    rex_do_json_with_timeout(bin, session, action, args, DIALOG_TIMEOUT)
}

/// A dialog result only proceeds when no `why` reason is set.
pub(crate) fn why_set(value: &Value) -> bool {
    match value.get("why") {
        None | Some(Value::Null) => false,
        Some(Value::String(reason)) => !reason.is_empty(),
        Some(_) => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_action_phrases_are_recognized() {
        assert!(looks_like_missing_action(
            "Error: unknown action \"explorer_pick\""
        ));
        assert!(looks_like_missing_action("no such action: explorer_pick"));
        assert!(!looks_like_missing_action("connection refused"));
    }
}
