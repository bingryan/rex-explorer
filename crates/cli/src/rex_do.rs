//! Shared bounded runner for `rex do --json …` dialog actions.
//!
//! Used by the Git workspace pane and the sidebar's native context menus.
//! Every call runs the Rex CLI in its own process group, caps its lifetime,
//! kills the whole group on timeout, and returns `None`/an error instead of
//! hanging the caller when the app never answers.

use std::io::Read;
use std::process::{Command, Stdio};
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
    #[cfg(unix)]
    unsafe {
        libc::kill(-(pid as i32), libc::SIGKILL);
    }
    let _ = child.kill();
    let _ = child.wait();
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

/// Run one `rex do` dialog call bounded by [`DIALOG_TIMEOUT`].
pub(crate) fn rex_do_json_result(
    bin: &str,
    session: &str,
    action: &str,
    args: &Value,
) -> Result<Value, RexDoError> {
    rex_do_json_result_with_timeout(bin, session, action, args, DIALOG_TIMEOUT)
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
