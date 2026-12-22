//! Typed errors for Git execution.

use std::path::PathBuf;
use std::time::Duration;

/// Every failure from the bounded Git executor or its parsers.
#[derive(Debug, thiserror::Error)]
pub enum GitError {
    #[error("git binary not found")]
    GitNotFound,
    #[error("not a git repository: {}", .path.display())]
    NotARepository { path: PathBuf },
    #[error("unsupported object format {0}")]
    UnsupportedObjectFormat(String),
    #[error("git {args} timed out after {after:?}")]
    Timeout { args: String, after: Duration },
    #[error("git lock held: {}", .lock.display())]
    LockHeld { lock: PathBuf },
    #[error("git conflict: {stderr}")]
    Conflict { stderr: String },
    #[error("{operation} is empty")]
    Empty { operation: String },
    #[error("Branch has diverged: {ahead} ahead, {behind} behind")]
    Diverged { ahead: u32, behind: u32 },
    #[error("no upstream branch configured for {branch}")]
    NoUpstream { branch: String },
    #[error("push rejected — pull first to integrate remote changes: {stderr}")]
    PushRejected { stderr: String },
    #[error("authentication required — run `git fetch` in a terminal once to cache credentials")]
    AuthenticationRequired,
    #[error("git {args} cancelled")]
    Cancelled { args: String },
    #[error("git failed (code {code:?}): {stderr}")]
    Failed { code: Option<i32>, stderr: String },
    #[error("binary file: {}", .path.display())]
    Binary { path: PathBuf },
    #[error("file larger than {limit} bytes ({} bytes): {}", .size, .path.display())]
    TooLarge {
        path: PathBuf,
        size: u64,
        limit: usize,
    },
    #[error("git parse error ({what}): {detail}")]
    Parse { what: &'static str, detail: String },
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

impl GitError {
    /// Short machine-friendly kind for CLI error messages and logs.
    pub fn kind(&self) -> &'static str {
        match self {
            GitError::GitNotFound => "GitNotFound",
            GitError::NotARepository { .. } => "NotARepository",
            GitError::UnsupportedObjectFormat(_) => "UnsupportedObjectFormat",
            GitError::Timeout { .. } => "Timeout",
            GitError::LockHeld { .. } => "LockHeld",
            GitError::Conflict { .. } => "Conflict",
            GitError::Empty { .. } => "Empty",
            GitError::Diverged { .. } => "Diverged",
            GitError::NoUpstream { .. } => "NoUpstream",
            GitError::PushRejected { .. } => "PushRejected",
            GitError::AuthenticationRequired => "AuthenticationRequired",
            GitError::Cancelled { .. } => "Cancelled",
            GitError::Binary { .. } => "Binary",
            GitError::TooLarge { .. } => "TooLarge",
            GitError::Failed { .. } => "Failed",
            GitError::Parse { .. } => "Parse",
            GitError::Io(_) => "Io",
        }
    }
}
