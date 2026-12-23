//! One bounded, non-interactive Git executor.
//!
//! Every Git process in `rex-explorer` goes through [`GitCommand`]: argument
//! arrays only (never a shell), fixed non-interactive environment, a hard
//! timeout, process-group kill on timeout, and capped stdout/stderr drained
//! on threads so the child can never deadlock on a full pipe.

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, LazyLock, Mutex};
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
/// Timeout for network operations (`fetch`, `pull`, `push`).
pub const TIMEOUT_NETWORK: Duration = Duration::from_secs(120);

/// Default stdout cap: 16 MiB. Large enough for any normal page/blob while
/// still bounding memory for a runaway command.
pub const DEFAULT_MAX_STDOUT: usize = 16 * 1024 * 1024;
/// Stderr is kept up to 8 KiB for error classification and messages.
const MAX_STDERR: usize = 8 * 1024;

/// Cooperative cancellation shared with a running command's caller.
#[derive(Debug, Clone, Default)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    pub fn new() -> Self {
        Self(Arc::new(AtomicBool::new(false)))
    }

    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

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
    kill_on_cap: bool,
    network: bool,
    cancel: Option<CancelToken>,
    env_remove: Vec<OsString>,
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
            kill_on_cap: false,
            network: false,
            cancel: None,
            env_remove: Vec::new(),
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

    /// Stop reading and kill the process group once stdout reaches
    /// `max_stdout`, returning the capped output as a truncated success.
    pub fn kill_on_cap(mut self, enabled: bool) -> Self {
        self.kill_on_cap = enabled;
        self
    }

    /// Mark the command as a network operation (`fetch`, `pull`, `push`).
    /// Only network commands resolve the user's SSH command and enforce
    /// non-interactive `BatchMode=yes`.
    pub fn network(mut self, enabled: bool) -> Self {
        self.network = enabled;
        self
    }

    /// Cancel the command cooperatively: the process group is killed and the
    /// command returns [`GitError::Cancelled`].
    pub fn cancel_token(mut self, token: CancelToken) -> Self {
        self.cancel = Some(token);
        self
    }

    /// Remove one environment variable from the child process. The executor
    /// sets `GIT_LITERAL_PATHSPECS=1` for direct path arguments; commands
    /// whose own internals rely on pathspec magic (for example `git stash
    /// push -u`, which runs `git clean ... :/`) must opt out.
    pub fn env_remove(mut self, name: impl AsRef<OsStr>) -> Self {
        self.env_remove.push(name.as_ref().to_os_string());
        self
    }

    /// Run the command and return its capped stdout.
    pub fn run(self) -> Result<GitOutput, GitError> {
        let repo = self.repo;
        let (code, output, stderr) = self.run_unchecked()?;
        if code != Some(0) {
            return Err(classify(repo, code, &stderr));
        }
        Ok(output)
    }

    /// Run the command and return its exit code and streams without
    /// classifying a non-zero exit as an error.
    pub fn run_unchecked(self) -> Result<(Option<i32>, GitOutput, String), GitError> {
        let display_args = self.display_args();
        if self.cancel.as_ref().is_some_and(CancelToken::is_cancelled) {
            return Err(GitError::Cancelled { args: display_args });
        }
        let mut command = Command::new(git_bin());
        command
            .arg("-C")
            .arg(self.repo)
            .args(&self.args)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GCM_INTERACTIVE", "never")
            .env("GIT_ASKPASS", failing_askpass())
            .env("SSH_ASKPASS_REQUIRE", "never")
            .env("LC_ALL", "C")
            .env("GIT_PAGER", "cat")
            .env("GIT_EDITOR", "true")
            .env("GIT_SEQUENCE_EDITOR", "true")
            .env("GIT_LITERAL_PATHSPECS", "1")
            .stdin(if self.stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command.env_remove("GIT_SSH_COMMAND");
        if self.network
            && let Some(ssh_command) = resolve_ssh_command(self.repo)
        {
            command.env("GIT_SSH_COMMAND", ssh_command);
        }
        command.env_remove("SSH_ASKPASS");
        for name in &self.env_remove {
            command.env_remove(name);
        }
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
        let kill_on_cap = self.kill_on_cap;
        let capped = Arc::new(AtomicBool::new(false));
        let stdout_reader = child
            .stdout
            .take()
            .map(|pipe| spawn_reader(pipe, self.max_stdout, kill_on_cap, Arc::clone(&capped)));
        let stderr_reader = child
            .stderr
            .take()
            .map(|pipe| spawn_reader(pipe, MAX_STDERR, false, Arc::new(AtomicBool::new(false))));
        let stdin_tx = match (self.stdin, child.stdin.take()) {
            (Some(bytes), Some(mut pipe)) => Some(std::thread::spawn(move || {
                let _ = pipe.write_all(&bytes);
            })),
            _ => None,
        };

        let deadline = Instant::now() + self.timeout;
        let timeout_err = || GitError::Timeout {
            args: display_args.clone(),
            after: self.timeout,
        };
        let status = loop {
            if kill_on_cap && capped.load(Ordering::SeqCst) {
                kill_group(&mut child, pid);
                let _ = child.wait();
                drop(stdin_tx);
                let Some((stdout, truncated)) = recv_reader(stdout_reader, deadline) else {
                    return Err(timeout_err());
                };
                let _ = recv_reader(stderr_reader, deadline);
                return Ok((Some(0), GitOutput { stdout, truncated }, String::new()));
            }
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if self.cancel.as_ref().is_some_and(CancelToken::is_cancelled) => {
                    kill_group(&mut child, pid);
                    let _ = child.wait();
                    drop(stdin_tx);
                    return Err(GitError::Cancelled {
                        args: display_args.clone(),
                    });
                }
                Ok(None) if Instant::now() >= deadline => {
                    kill_group(&mut child, pid);
                    let _ = child.wait();
                    drop(stdin_tx);
                    return Err(timeout_err());
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(5)),
                Err(err) => {
                    kill_group(&mut child, pid);
                    return Err(GitError::Io(err));
                }
            }
        };
        if let Some(tx) = stdin_tx {
            join_until(tx, deadline);
        }
        // Readers must finish before the same deadline: a descendant that
        // escaped the process group can keep the pipes open forever.
        let Some((stdout, truncated)) = recv_reader(stdout_reader, deadline) else {
            kill_group(&mut child, pid);
            return Err(timeout_err());
        };
        let Some((stderr_bytes, _)) = recv_reader(stderr_reader, deadline) else {
            kill_group(&mut child, pid);
            return Err(timeout_err());
        };
        let stderr = String::from_utf8_lossy(&stderr_bytes).into_owned();
        Ok((status.code(), GitOutput { stdout, truncated }, stderr))
    }

    fn display_args(&self) -> String {
        let joined = self
            .args
            .iter()
            .map(|a| a.to_string_lossy())
            .collect::<Vec<_>>()
            .join(" ");
        sanitize_remote_urls(&joined)
    }
}

/// A helper that always fails, so Git never opens a credential prompt.
fn failing_askpass() -> &'static str {
    if Path::new("/bin/false").exists() {
        "/bin/false"
    } else {
        "false"
    }
}

/// Whether `GIT_SSH` names plain `ssh` (no arguments, so wrapping it in
/// `GIT_SSH_COMMAND` preserves its behavior).
fn is_plain_ssh(program: &OsStr) -> bool {
    let text = program.to_string_lossy();
    if text.is_empty() || text.chars().any(|ch| ch.is_whitespace()) {
        return false;
    }
    Path::new(program)
        .file_name()
        .and_then(OsStr::to_str)
        .is_some_and(|name| matches!(name, "ssh" | "ssh.exe"))
}

/// A definitive `core.sshCommand` probe answer: config exit 0 with a value
/// or exit 1 without one. Timeouts and spawn failures are not cached.
enum SshConfigProbe {
    Definite(Option<OsString>),
    Unavailable,
}

/// Read `core.sshCommand` for `repo` with a bounded probe. Missing
/// repository or config returns a definite `None`.
fn config_ssh_command(repo: &Path) -> SshConfigProbe {
    let has_repo = repo.join(".git").exists()
        || (repo.join("HEAD").is_file() && repo.join("objects").is_dir());
    if !has_repo {
        return SshConfigProbe::Definite(None);
    }
    let mut command = Command::new(git_bin());
    command
        .arg("-C")
        .arg(repo)
        .args(["config", "--get", "core.sshCommand"])
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(_) => return SshConfigProbe::Unavailable,
    };
    let pid = child.id();
    let deadline = Instant::now() + TIMEOUT_PROBE;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() >= deadline => {
                kill_group(&mut child, pid);
                let _ = child.wait();
                return SshConfigProbe::Unavailable;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(2)),
            Err(_) => {
                kill_group(&mut child, pid);
                let _ = child.wait();
                return SshConfigProbe::Unavailable;
            }
        }
    };
    if !status.success() {
        return if status.code() == Some(1) {
            SshConfigProbe::Definite(None)
        } else {
            SshConfigProbe::Unavailable
        };
    }
    let Some(mut stdout) = child.stdout.take() else {
        return SshConfigProbe::Unavailable;
    };
    let mut bytes = Vec::new();
    if stdout.read_to_end(&mut bytes).is_err() {
        return SshConfigProbe::Unavailable;
    }
    let text = String::from_utf8_lossy(&bytes);
    let value = text.trim();
    if value.is_empty() || value.contains('\n') {
        return SshConfigProbe::Definite(None);
    }
    SshConfigProbe::Definite(Some(OsString::from(value)))
}

/// Cache of definite `core.sshCommand` probe answers keyed by repository
/// path for the process lifetime. `GIT_SSH_COMMAND`/`GIT_SSH` stay read live
/// because they are free to inspect and may change between calls.
static SSH_CONFIG_CACHE: LazyLock<Mutex<HashMap<PathBuf, Option<OsString>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

static SSH_CONFIG_FALLBACK_NOTE: AtomicBool = AtomicBool::new(false);

fn cached_config_ssh_command(repo: &Path) -> Option<OsString> {
    if let Ok(cache) = SSH_CONFIG_CACHE.lock()
        && let Some(value) = cache.get(repo)
    {
        return value.clone();
    }
    match config_ssh_command(repo) {
        SshConfigProbe::Definite(value) => {
            if let Ok(mut cache) = SSH_CONFIG_CACHE.lock() {
                cache.insert(repo.to_path_buf(), value.clone());
            }
            value
        }
        SshConfigProbe::Unavailable => {
            if !SSH_CONFIG_FALLBACK_NOTE.swap(true, Ordering::SeqCst) {
                eprintln!(
                    "rex-explorer: core.sshCommand probe timed out or failed; falling back to plain ssh for this command"
                );
            }
            None
        }
    }
}

/// Insert `-o BatchMode=yes` so it wins over the user's own options: ssh
/// keeps the first value it sees. When the command's program parses as plain
/// `ssh` the option is placed right after the program; for a script wrapper
/// (whose program is not `ssh`) parsing arguments reliably is impossible, so
/// the option is appended as before and the wrapper is responsible for not
/// overriding it.
fn with_batch_mode(command: OsString) -> OsString {
    let text = command.to_string_lossy();
    if let Some((end, program)) = command_program(&text)
        && is_plain_ssh(OsStr::new(&program))
    {
        let mut out = String::with_capacity(text.len() + 19);
        out.push_str(&text[..end]);
        out.push_str(" -o BatchMode=yes");
        out.push_str(&text[end..]);
        return OsString::from(out);
    }
    let mut command = command;
    command.push(" -o BatchMode=yes");
    command
}

/// Parse the program token of a shell-style command string. Returns the byte
/// offset just past the token and the unquoted program text.
fn command_program(command: &str) -> Option<(usize, String)> {
    let start = command.len() - command.trim_start().len();
    let rest = &command[start..];
    let first = rest.chars().next()?;
    if first == '\'' || first == '"' {
        let quote = first;
        let mut program = String::new();
        let mut escaped = false;
        let mut end = None;
        let body_start = start + first.len_utf8();
        for (offset, ch) in command[body_start..].char_indices() {
            let absolute = body_start + offset;
            if quote == '"' && escaped {
                program.push(ch);
                escaped = false;
                continue;
            }
            if quote == '"' && ch == '\\' {
                escaped = true;
                continue;
            }
            if ch == quote {
                end = Some(absolute + ch.len_utf8());
                break;
            }
            program.push(ch);
        }
        Some((end?, program))
    } else {
        let end = rest
            .char_indices()
            .find(|(_, ch)| ch.is_whitespace())
            .map(|(offset, _)| start + offset)
            .unwrap_or(command.len());
        Some((end, command[start..end].to_string()))
    }
}

/// Resolve the user's SSH command in Git's order and enforce
/// `-o BatchMode=yes` so SSH fails instead of prompting:
/// `GIT_SSH_COMMAND` → `core.sshCommand` → `GIT_SSH` → plain `ssh`.
///
/// `GIT_SSH` is a program with no arguments. It is wrapped as
/// `"$GIT_SSH" -o BatchMode=yes` only when it is plain `ssh`. For any other
/// `GIT_SSH` wrapper `None` is returned: `GIT_SSH` is left alone and
/// `GIT_SSH_COMMAND` stays unset, so non-interactive `BatchMode` is then the
/// wrapper's responsibility.
fn resolve_ssh_command(repo: &Path) -> Option<OsString> {
    if let Some(existing) = std::env::var_os("GIT_SSH_COMMAND").filter(|value| !value.is_empty()) {
        return Some(with_batch_mode(existing));
    }
    if let Some(config) = cached_config_ssh_command(repo) {
        return Some(with_batch_mode(config));
    }
    if let Some(git_ssh) = std::env::var_os("GIT_SSH").filter(|value| !value.is_empty()) {
        if is_plain_ssh(&git_ssh) {
            return Some(OsString::from("\"$GIT_SSH\" -o BatchMode=yes"));
        }
        return None;
    }
    Some(OsString::from("ssh -o BatchMode=yes"))
}

/// Whether a URL authority is `host:<digits>` (a port, not credentials).
fn authority_is_host_port(authority: &str) -> bool {
    let Some((host, port)) = authority.split_once(':') else {
        return false;
    };
    !host.is_empty()
        && !host.contains('@')
        && !port.is_empty()
        && port.bytes().all(|byte| byte.is_ascii_digit())
}

/// Remove credentials from every `scheme://...` URL in text.
/// Applied before any Git stderr, error, timeout argument list, notice, or
/// JSON output so credentials never surface.
pub fn sanitize_remote_urls(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0usize;
    while let Some(relative) = text[cursor..].find("://") {
        let scheme_end = cursor + relative;
        let mut scheme_start = scheme_end;
        for (offset, ch) in text[cursor..scheme_end].char_indices().rev() {
            if ch.is_ascii_alphanumeric() || matches!(ch, '+' | '-' | '.') {
                scheme_start = cursor + offset;
            } else {
                break;
            }
        }
        out.push_str(&text[cursor..scheme_start]);
        let authority_start = scheme_end + 3;
        let authority_end = text[authority_start..]
            .char_indices()
            .find(|(_, ch)| ch.is_whitespace() || ch.is_control() || matches!(ch, '/' | '?' | '#'))
            .map(|(offset, _)| authority_start + offset)
            .unwrap_or(text.len());
        let authority = &text[authority_start..authority_end];
        if let Some(at) = authority.rfind('@') {
            let userinfo = &authority[..at];
            out.push_str(&text[scheme_start..authority_start]);
            if userinfo.contains(':') {
                // Colon userinfo is credentials (user:password); strip it entirely.
                out.push_str(&authority[at + 1..]);
            } else {
                // Colon-less userinfo could be a disguised host; keep the visible shape as ***@host.
                out.push_str("***@");
                out.push_str(&authority[at + 1..]);
            }
            cursor = authority_end;
        } else if authority.contains(':') && !authority_is_host_port(authority) {
            // The authority was cut at a path delimiter (`/ ? #`), but the
            // userinfo may contain one too (`https://u:p/x@host`). Recover the
            // last `@` before the next whitespace/control/token delimiter and
            // strip colon-bearing userinfo so credentials cannot leak.
            let token_end = text[authority_start..]
                .char_indices()
                .find(|(_, ch)| {
                    ch.is_whitespace() || ch.is_control() || matches!(ch, '\'' | '"' | ')' | ',')
                })
                .map(|(offset, _)| authority_start + offset)
                .unwrap_or(text.len());
            let token = &text[authority_start..token_end];
            let hidden = token.rfind('@').filter(|at| token[..*at].contains(':'));
            if let Some(at) = hidden {
                out.push_str(&text[scheme_start..authority_start]);
                out.push_str(&token[at + 1..]);
                cursor = token_end;
            } else {
                out.push_str(&text[scheme_start..authority_end]);
                cursor = authority_end;
            }
        } else {
            out.push_str(&text[scheme_start..authority_end]);
            cursor = authority_end;
        }
    }
    out.push_str(&text[cursor..]);
    out
}

fn git_bin() -> String {
    std::env::var(GIT_BIN_ENV)
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "git".to_string())
}

struct Reader {
    rx: Receiver<(Vec<u8>, bool)>,
    handle: std::thread::JoinHandle<()>,
}

fn spawn_reader<R: Read + Send + 'static>(
    mut pipe: R,
    cap: usize,
    kill_on_cap: bool,
    capped: Arc<AtomicBool>,
) -> Reader {
    let (tx, rx) = mpsc::channel();
    let handle = std::thread::spawn(move || {
        let mut out = Vec::new();
        let mut truncated = false;
        let mut buf = [0u8; 8192];
        loop {
            match pipe.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    let remaining = cap.saturating_sub(out.len());
                    if n > remaining {
                        out.extend_from_slice(&buf[..remaining]);
                        truncated = true;
                        if kill_on_cap {
                            capped.store(true, Ordering::SeqCst);
                            break;
                        }
                        // Keep draining and discarding: closing the pipe
                        // early would SIGPIPE the writer and turn a
                        // truncated success into Failed{code:141}.
                        continue;
                    }
                    out.extend_from_slice(&buf[..n]);
                }
                Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        let _ = tx.send((out, truncated));
    });
    Reader { rx, handle }
}

/// Wait for a helper thread until `deadline`; on expiry detach it rather
/// than blocking on a pipe a descendant may hold open.
fn join_until(handle: std::thread::JoinHandle<()>, deadline: Instant) {
    while !handle.is_finished() {
        if Instant::now() >= deadline {
            return;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    let _ = handle.join();
}

/// Receive one reader result before `deadline`. On expiry the reader thread is
/// detached: joining it could block on a pipe held by an escaped descendant.
fn recv_reader(reader: Option<Reader>, deadline: Instant) -> Option<(Vec<u8>, bool)> {
    let reader = reader?;
    let remaining = deadline.saturating_duration_since(Instant::now());
    match reader.rx.recv_timeout(remaining) {
        Ok(value) => {
            let _ = reader.handle.join();
            Some(value)
        }
        Err(_) => {
            drop(reader);
            None
        }
    }
}

fn kill_group(child: &mut std::process::Child, pid: u32) {
    #[cfg(unix)]
    unsafe {
        libc::kill(-(pid as i32), libc::SIGKILL);
    }
    let _ = child.kill();
}

/// Map a non-zero exit to a typed error. Shared with callers that run a
/// command unchecked because some exit codes are expected results.
pub(crate) fn classify(repo: &Path, code: Option<i32>, stderr: &str) -> GitError {
    let sanitized = sanitize_remote_urls(stderr);
    let lower = sanitized.to_ascii_lowercase();
    if lower.contains("not a git repository") {
        return GitError::NotARepository {
            path: repo.to_path_buf(),
        };
    }
    if let Some(lock) = lock_path(&sanitized, repo) {
        return GitError::LockHeld { lock };
    }
    if is_authentication_failure(&lower) {
        return GitError::AuthenticationRequired;
    }
    if sanitized.contains("CONFLICT") || lower.contains("could not apply") {
        return GitError::Conflict { stderr: sanitized };
    }
    GitError::Failed {
        code,
        stderr: sanitized,
    }
}

fn is_authentication_failure(lower: &str) -> bool {
    lower.contains("authentication failed")
        || lower.contains("could not read username")
        || lower.contains("terminal prompts disabled")
        || lower.contains("permission denied (publickey")
        || lower.contains("no such identity")
        || lower.contains("the requested url returned error: 401")
        || lower.contains("the requested url returned error: 403")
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
