use std::path::PathBuf;
use std::process::{ExitStatus, Stdio};

use rex_explorer_plugin_api::manifest::Entrypoint;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::{Child, Command};
use tokio::task::JoinHandle;

use crate::error::{Result, RuntimeError};
use crate::rpc::{RpcConnection, RpcOptions};

/// Environment variables passed through to plugins by default. Everything else
/// (tokens, API keys, provider config) is withheld from untrusted plugins.
const ENV_ALLOWLIST: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "TMPDIR",
    "TMP",
    "TEMP",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "TERM",
    "SHELL",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_CACHE_HOME",
];

/// Maximum bytes buffered for a single stderr line before it is truncated and
/// the remainder of the line discarded. Keeps a hostile plugin from exhausting
/// host memory via stderr.
const MAX_STDERR_LINE_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone)]
pub struct SpawnConfig {
    pub program: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub cwd: Option<PathBuf>,
    pub plugin_id: Option<String>,
}

impl SpawnConfig {
    pub fn from_entrypoint(entrypoint: &Entrypoint) -> Self {
        Self {
            program: entrypoint.command.clone(),
            args: entrypoint.args.clone(),
            env: Vec::new(),
            cwd: None,
            plugin_id: None,
        }
    }

    pub fn with_env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.push((key.into(), value.into()));
        self
    }

    pub fn with_cwd(mut self, dir: impl Into<PathBuf>) -> Self {
        self.cwd = Some(dir.into());
        self
    }

    pub fn with_program(mut self, program: impl Into<String>) -> Self {
        self.program = program.into();
        self
    }

    pub fn with_plugin_id(mut self, plugin_id: impl Into<String>) -> Self {
        self.plugin_id = Some(plugin_id.into());
        self
    }
}

#[cfg(unix)]
fn kill_pid(pid: u32) {
    // Best-effort SIGKILL of the spawned child. The Child handle remains owned by
    // ProcessHost for reaping; kill on a dead pid is harmless (ESRCH).
    unsafe {
        libc::kill(pid as i32, libc::SIGKILL);
    }
}

#[cfg(not(unix))]
fn kill_pid(_pid: u32) {}

/// Spawning a freshly written (or just-replaced) binary can transiently fail
/// with ETXTBSY (`Text file busy`, errno 26) on Linux: a writer still holds
/// the file while exec opens it. Retry a few times with a short backoff so
/// installing a plugin and starting it in quick succession never fails.
const TXTBSY_ATTEMPTS: u32 = 8;
const TXTBSY_DELAY_MS: u64 = 25;

async fn spawn_with_txtbsy_retry(command: &mut Command) -> std::io::Result<Child> {
    let mut attempt = 0;
    loop {
        match command.spawn() {
            Ok(child) => return Ok(child),
            Err(error) if is_txtbsy(&error) && attempt < TXTBSY_ATTEMPTS => {
                attempt += 1;
                tokio::time::sleep(std::time::Duration::from_millis(TXTBSY_DELAY_MS)).await;
            }
            Err(error) => return Err(error),
        }
    }
}

#[cfg(unix)]
fn is_txtbsy(error: &std::io::Error) -> bool {
    error.raw_os_error() == Some(26)
}

#[cfg(not(unix))]
fn is_txtbsy(_error: &std::io::Error) -> bool {
    false
}

pub struct ProcessHost {
    child: Child,
    rpc: RpcConnection,
    pid: Option<u32>,
    exit_status: Option<ExitStatus>,
    _stderr_task: JoinHandle<()>,
}

impl ProcessHost {
    pub async fn spawn(config: &SpawnConfig, rpc_options: RpcOptions) -> Result<Self> {
        let mut command = Command::new(&config.program);
        command
            .args(&config.args)
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        for key in ENV_ALLOWLIST {
            if let Ok(value) = std::env::var(key) {
                command.env(key, value);
            }
        }
        command.envs(config.env.iter().map(|(key, value)| (key, value)));
        if let Some(cwd) = &config.cwd {
            command.current_dir(cwd);
        }

        let mut child = match spawn_with_txtbsy_retry(&mut command).await {
            Ok(child) => child,
            Err(error) => {
                return Err(RuntimeError::Spawn(format!(
                    "failed to spawn plugin `{}`: {error}",
                    config.program
                )));
            }
        };

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| RuntimeError::Spawn("plugin stdin was not piped".to_string()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| RuntimeError::Spawn("plugin stdout was not piped".to_string()))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| RuntimeError::Spawn("plugin stderr was not piped".to_string()))?;
        let pid = child.id();

        let rpc = RpcConnection::new(stdout, stdin, rpc_options);

        if let Some(child_pid) = pid {
            // When the plugin's stdout closes (EOF, IO error, or strikes exhausted),
            // make sure the process is terminated even if nobody polls the manager.
            let mut closed_rx = rpc.subscribe_closed();
            tokio::spawn(async move {
                loop {
                    if closed_rx.borrow().is_some() {
                        kill_pid(child_pid);
                        break;
                    }
                    if closed_rx.changed().await.is_err() {
                        break;
                    }
                }
            });
        }

        let plugin_id = config.plugin_id.clone().unwrap_or_default();
        let stderr_task = tokio::spawn(forward_stderr(stderr, plugin_id));

        Ok(Self {
            child,
            rpc,
            pid,
            exit_status: None,
            _stderr_task: stderr_task,
        })
    }

    pub fn rpc(&self) -> &RpcConnection {
        &self.rpc
    }

    pub fn pid(&self) -> Option<u32> {
        self.pid
    }

    pub async fn kill(&mut self) -> Result<()> {
        if self.exit_status.is_some() {
            return Ok(());
        }
        if self.child.try_wait().map_err(RuntimeError::Io)?.is_none()
            && let Err(error) = self.child.start_kill()
            && self.child.try_wait().map_err(RuntimeError::Io)?.is_none()
        {
            return Err(RuntimeError::Io(error));
        }
        self.wait().await.map(|_| ())
    }

    pub async fn wait(&mut self) -> Result<ExitStatus> {
        if let Some(status) = self.exit_status {
            return Ok(status);
        }
        let status = self.child.wait().await.map_err(RuntimeError::Io)?;
        self.exit_status = Some(status);
        Ok(status)
    }

    pub fn try_wait(&mut self) -> Result<Option<ExitStatus>> {
        if let Some(status) = self.exit_status {
            return Ok(Some(status));
        }
        let status = self.child.try_wait().map_err(RuntimeError::Io)?;
        if let Some(status) = status {
            self.exit_status = Some(status);
        }
        Ok(status)
    }
}

async fn forward_stderr<R: AsyncRead + Unpin>(mut reader: R, plugin_id: String) {
    let mut buf = [0u8; 4096];
    let mut line: Vec<u8> = Vec::new();
    let mut discarding = false;
    let mut truncated = false;

    loop {
        let n = match reader.read(&mut buf).await {
            Ok(0) => break,
            Ok(n) => n,
            Err(error) => {
                tracing::debug!(target: "plugin", plugin_id = %plugin_id, %error, "stderr read failed");
                break;
            }
        };
        for &byte in &buf[..n] {
            if discarding {
                if byte == b'\n' {
                    discarding = false;
                }
                continue;
            }
            if byte == b'\n' {
                let text = String::from_utf8_lossy(&line);
                let text = text.trim_end_matches('\r');
                tracing::info!(target: "plugin", plugin_id = %plugin_id, truncated, line = %text);
                line.clear();
                truncated = false;
            } else if line.len() >= MAX_STDERR_LINE_BYTES {
                let text = String::from_utf8_lossy(&line);
                tracing::warn!(target: "plugin", plugin_id = %plugin_id, truncated = true, line = %text);
                line.clear();
                truncated = true;
                discarding = true;
            } else {
                line.push(byte);
            }
        }
    }
    if !line.is_empty() {
        let text = String::from_utf8_lossy(&line);
        tracing::info!(target: "plugin", plugin_id = %plugin_id, truncated, line = %text);
    }
}
