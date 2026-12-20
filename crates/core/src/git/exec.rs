//! One bounded, non-interactive Git executor.
//!
//! Every Git process in `rex-explorer` goes through [`GitCommand`]: argument
//! arrays only (never a shell), fixed non-interactive environment, a hard
//! timeout, process-group kill on timeout, and capped stdout/stderr drained
//! on threads so the child can never deadlock on a full pipe.

use std::ffi::{OsStr, OsString};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use super::error::GitError;

/// Overrides the git binary path (same override as the official git plugin).
pub const GIT_BIN_ENV: &str = "REX_EXPLORER_GIT_BIN";

/// Timeout for quick probes (`rev-parse`, `.git` discovery).
pub const TIMEOUT_PROBE: Duration = Duration::from_secs(2);
/// Timeout for reads (`status`, `log`, `show`, `diff`, `for-each-ref`).
pub const TIMEOUT_QUERY: Duration = Duration::from_secs(5);
/// Timeout for writes (`add`, `restore`, `commit`; hooks may run).
pub const TIMEOUT_WRITE: Duration = Duration::from_secs(30);

/// Default stdout cap: 16 MiB. Large enough for any normal page/blob while
/// still bounding memory for a runaway command.
pub const DEFAULT_MAX_STDOUT: usize = 16 * 1024 * 1024;
/// Stderr is kept up to 8 KiB for error classification and messages.
const MAX_STDERR: usize = 8 * 1024;

/// Whether a command may modify the repository. Reads disable optional locks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitAccess {
    Read,
    Write,
}

/// The successful output of a bounded Git command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitOutput {
    pub stdout: Vec<u8>,
    pub truncated: bool,
}

/// Builder for one Git invocation against one repository.
#[derive(Debug, Clone)]
pub struct GitCommand<'a> {
    repo: &'a Path,
    args: Vec<OsString>,
    timeout: Duration,
    max_stdout: usize,
    stdin: Option<Vec<u8>>,
    kind: GitAccess,
}

impl<'a> GitCommand<'a> {
    /// Start a read command against `repo` with query timeout and default cap.
    pub fn new(repo: &'a Path) -> Self {
        Self {
            repo,
            args: Vec::new(),
            timeout: TIMEOUT_QUERY,
            max_stdout: DEFAULT_MAX_STDOUT,
            stdin: None,
            kind: GitAccess::Read,
        }
    }

    /// Start a read command with the given arguments.
    pub fn read<I, S>(repo: &'a Path, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        Self::new(repo).args(args)
    }

    /// Start a write command with the write timeout.
    pub fn write<I, S>(repo: &'a Path, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        Self::new(repo)
            .args(args)
            .access(GitAccess::Write)
            .timeout(TIMEOUT_WRITE)
    }

    pub fn arg(mut self, arg: impl AsRef<OsStr>) -> Self {
        self.args.push(arg.as_ref().to_os_string());
        self
    }

    pub fn args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.args
            .extend(args.into_iter().map(|a| a.as_ref().to_os_string()));
        self
    }

    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn max_stdout(mut self, max_stdout: usize) -> Self {
        self.max_stdout = max_stdout;
        self
    }

    pub fn stdin(mut self, bytes: impl Into<Vec<u8>>) -> Self {
        self.stdin = Some(bytes.into());
        self
    }

    pub fn access(mut self, kind: GitAccess) -> Self {
        self.kind = kind;
        self
    }

    /// Run the command and return its capped stdout.
    pub fn run(self) -> Result<GitOutput, GitError> {
        let display_args = self.display_args();
        let mut command = Command::new(git_bin());
        command
            .arg("-C")
            .arg(self.repo)
            .args(&self.args)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("LC_ALL", "C")
            .env("GIT_PAGER", "cat")
            .env("GIT_EDITOR", "true")
            .stdin(if self.stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if self.kind == GitAccess::Read {
            command.env("GIT_OPTIONAL_LOCKS", "0");
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(err) if err.kind() == ErrorKind::NotFound => return Err(GitError::GitNotFound),
            Err(err) => return Err(GitError::Io(err)),
        };
        let pid = child.id();
        let stdout_rx = child
            .stdout
            .take()
            .map(|pipe| spawn_reader(pipe, self.max_stdout));
        let stderr_rx = child
            .stderr
            .take()
            .map(|pipe| spawn_reader(pipe, MAX_STDERR));
        let stdin_tx = match (self.stdin, child.stdin.take()) {
            (Some(bytes), Some(mut pipe)) => Some(std::thread::spawn(move || {
                let _ = pipe.write_all(&bytes);
            })),
            _ => None,
        };

        let deadline = Instant::now() + self.timeout;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if Instant::now() >= deadline => {
                    #[cfg(unix)]
                    unsafe {
                        libc::kill(-(pid as i32), libc::SIGKILL);
                    }
                    let _ = child.kill();
                    let _ = child.wait();
                    if let Some(tx) = stdin_tx {
                        let _ = tx.join();
                    }
                    if let Some(rx) = stdout_rx {
                        let _ = rx.join();
                    }
                    if let Some(rx) = stderr_rx {
                        let _ = rx.join();
                    }
                    return Err(GitError::Timeout {
                        args: display_args,
                        after: self.timeout,
                    });
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(5)),
                Err(err) => return Err(GitError::Io(err)),
            }
        };
        if let Some(tx) = stdin_tx {
            let _ = tx.join();
        }
        let (stdout, truncated) = join_reader(stdout_rx);
        let (stderr_bytes, _) = join_reader(stderr_rx);
        let stderr = String::from_utf8_lossy(&stderr_bytes).into_owned();
        if !status.success() {
            return Err(classify(self.repo, status.code(), &stderr));
        }
        Ok(GitOutput { stdout, truncated })
    }

    fn display_args(&self) -> String {
        self.args
            .iter()
            .map(|a| a.to_string_lossy())
            .collect::<Vec<_>>()
            .join(" ")
    }
}

fn git_bin() -> String {
    std::env::var(GIT_BIN_ENV)
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "git".to_string())
}

fn spawn_reader<R: Read + Send + 'static>(
    mut pipe: R,
    cap: usize,
) -> std::thread::JoinHandle<(Vec<u8>, bool)> {
    std::thread::spawn(move || {
        let mut out = Vec::new();
        let mut truncated = false;
        let mut buf = [0u8; 8192];
        loop {
            match pipe.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    let remaining = cap.saturating_sub(out.len());
                    if n > remaining {
                        truncated = true;
                        out.extend_from_slice(&buf[..remaining]);
                    } else {
                        out.extend_from_slice(&buf[..n]);
                    }
                }
                Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        (out, truncated)
    })
}

fn join_reader(handle: Option<std::thread::JoinHandle<(Vec<u8>, bool)>>) -> (Vec<u8>, bool) {
    match handle {
        Some(handle) => handle.join().unwrap_or_else(|_| (Vec::new(), false)),
        None => (Vec::new(), false),
    }
}

fn classify(repo: &Path, code: Option<i32>, stderr: &str) -> GitError {
    let lower = stderr.to_ascii_lowercase();
    if lower.contains("not a git repository") {
        return GitError::NotARepository {
            path: repo.to_path_buf(),
        };
    }
    if let Some(lock) = lock_path(stderr, repo) {
        return GitError::LockHeld { lock };
    }
    if stderr.contains("CONFLICT") || lower.contains("could not apply") {
        return GitError::Conflict {
            stderr: stderr.to_string(),
        };
    }
    GitError::Failed {
        code,
        stderr: stderr.to_string(),
    }
}

fn lock_path(stderr: &str, repo: &Path) -> Option<PathBuf> {
    let mentions_lock = stderr.contains("index.lock")
        || (stderr.contains("Unable to create") && stderr.contains(".lock"));
    if !mentions_lock {
        return None;
    }
    for token in stderr.split_whitespace() {
        let cleaned = token
            .trim_matches(|c: char| matches!(c, '\'' | '"' | ':' | ',' | ';' | '(' | ')' | '.'));
        if cleaned.ends_with(".lock") {
            return Some(PathBuf::from(cleaned));
        }
    }
    Some(repo.join(".git/index.lock"))
}
