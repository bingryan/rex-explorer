//! Serialized Git writes for the workspace pane (design §6.3).
//!
//! One `GitWriter` thread per pane runs jobs one at a time from a queue.
//! Each job takes the per-repository pid lock under the per-user runtime
//! directory; a held lock fails visibly with
//! [`LOCK_HELD_MESSAGE`] instead of racing another window.

use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use rex_explorer_core::git::repo::{RepoPath, RepositoryContext};
use rex_explorer_core::git::write;

use super::socket;
use super::state::GitWorkspaceState;
use crate::lock;

/// User-visible error when another workspace window holds the repository lock.
pub const LOCK_HELD_MESSAGE: &str = "another rex-explorer window is writing to this repository";
/// Footer notice while a dialog is open.
pub const DIALOG_NOTICE: &str = "waiting for confirmation…";
/// Footer notice while a write is running.
pub const RUNNING_NOTICE: &str = "running git operation…";
/// How long a result notice replaces the footer hint.
pub const NOTICE_TTL: Duration = Duration::from_millis(2500);

fn short_hash(raw: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in raw.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// Per-repository pid lock path (design §6.3):
/// `<runtime dir>/rex-explorer-git-<hash(repo_root)>.lock`.
pub fn repo_lock_path(repo_root: &Path) -> PathBuf {
    let canonical = std::fs::canonicalize(repo_root).unwrap_or_else(|_| repo_root.to_path_buf());
    let hash = short_hash(&canonical.to_string_lossy());
    socket::runtime_dir().join(format!("rex-explorer-git-{hash:016x}.lock"))
}

/// One queued write operation.
#[derive(Debug, Clone)]
pub enum WriteJob {
    Stage {
        repo: RepositoryContext,
        paths: Vec<RepoPath>,
    },
    Unstage {
        repo: RepositoryContext,
        paths: Vec<RepoPath>,
    },
    Discard {
        repo: RepositoryContext,
        paths: Vec<RepoPath>,
    },
    Commit {
        repo: RepositoryContext,
        message: String,
    },
}

impl WriteJob {
    pub fn repo_root(&self) -> &Path {
        match self {
            WriteJob::Stage { repo, .. }
            | WriteJob::Unstage { repo, .. }
            | WriteJob::Discard { repo, .. }
            | WriteJob::Commit { repo, .. } => &repo.root,
        }
    }

    /// Success notice text for the footer.
    pub fn label(&self) -> String {
        match self {
            WriteJob::Stage { paths, .. } => format!("staged {} file(s)", paths.len()),
            WriteJob::Unstage { paths, .. } => format!("unstaged {} file(s)", paths.len()),
            WriteJob::Discard { paths, .. } => format!("discarded {} file(s)", paths.len()),
            WriteJob::Commit { .. } => "committed".to_string(),
        }
    }

    fn execute(self) -> Result<String, String> {
        let label = self.label();
        let result = match self {
            WriteJob::Stage { repo, paths } => write::stage(&repo, &paths),
            WriteJob::Unstage { repo, paths } => write::unstage(&repo, &paths),
            WriteJob::Discard { repo, paths } => write::discard(&repo, &paths),
            WriteJob::Commit { repo, message } => write::commit(&repo, &message),
        };
        result.map(|()| label).map_err(|error| error.to_string())
    }
}

/// Result of one queued job.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriteCompletion {
    pub label: String,
    pub result: Result<(), String>,
}

/// One background writer thread per pane.
pub struct GitWriter {
    tx: mpsc::Sender<WriteJob>,
    rx: mpsc::Receiver<WriteCompletion>,
}

impl GitWriter {
    pub fn spawn() -> Self {
        let (tx, job_rx) = mpsc::channel::<WriteJob>();
        let (result_tx, rx) = mpsc::channel::<WriteCompletion>();
        std::thread::spawn(move || {
            while let Ok(job) = job_rx.recv() {
                let label = job.label();
                let result = run_locked(job);
                let completion = WriteCompletion { label, result };
                if result_tx.send(completion).is_err() {
                    break;
                }
            }
        });
        Self { tx, rx }
    }

    pub fn submit(&self, job: WriteJob) -> bool {
        self.tx.send(job).is_ok()
    }

    pub fn try_recv(&self) -> Option<WriteCompletion> {
        self.rx.try_recv().ok()
    }

    pub fn recv_timeout(
        &self,
        timeout: Duration,
    ) -> Result<WriteCompletion, mpsc::RecvTimeoutError> {
        self.rx.recv_timeout(timeout)
    }
}

fn run_locked(job: WriteJob) -> Result<(), String> {
    let dir = socket::runtime_dir();
    lock::ensure_private_dir(&dir).map_err(|error| error.to_string())?;
    let lock_path = repo_lock_path(job.repo_root());
    let _guard = lock::acquire(&lock_path, Duration::from_millis(0)).map_err(|error| {
        if error.to_string().contains("held") {
            LOCK_HELD_MESSAGE.to_string()
        } else {
            error.to_string()
        }
    })?;
    job.execute().map(|_| ())
}

/// One operation result kept in the workspace state (full error text).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OperationResult {
    pub ok: bool,
    pub message: String,
}

/// Write/dialog state for the pane.
#[derive(Debug, Clone, Default)]
pub struct OperationState {
    pub running: bool,
    pub dialog_open: bool,
    pub last_result: Option<OperationResult>,
    /// When `last_result` arrived, used to expire the footer notice.
    pub result_at: Option<Instant>,
}

impl OperationState {
    /// Footer text for an in-flight state, if any.
    pub fn active_notice(&self) -> Option<&'static str> {
        if self.dialog_open {
            Some(DIALOG_NOTICE)
        } else if self.running {
            Some(RUNNING_NOTICE)
        } else {
            None
        }
    }

    /// Clear a result notice older than [`NOTICE_TTL`].
    pub fn expire_notice(&mut self, now: Instant) {
        if let Some(at) = self.result_at
            && now.saturating_duration_since(at) >= NOTICE_TTL
        {
            self.last_result = None;
            self.result_at = None;
        }
    }

    fn set_notice(&mut self, ok: bool, message: impl Into<String>, now: Instant) {
        self.last_result = Some(OperationResult {
            ok,
            message: message.into(),
        });
        self.result_at = Some(now);
    }
}

/// Refuse a write or dialog action while one is already running or open,
/// leaving a footer notice.
pub fn refuse_if_busy(state: &mut GitWorkspaceState, now: Instant) -> Option<String> {
    let reason = if state.op.dialog_open {
        "a dialog is already open".to_string()
    } else if state.op.running {
        "a git operation is already running".to_string()
    } else {
        return None;
    };
    state.op.set_notice(false, reason.clone(), now);
    Some(reason)
}

/// Mark a write as running (or refuse with a notice while busy).
pub fn begin_write(state: &mut GitWorkspaceState, now: Instant) -> Result<(), String> {
    if let Some(reason) = refuse_if_busy(state, now) {
        return Err(reason);
    }
    state.op.running = true;
    state.op.last_result = None;
    state.op.result_at = None;
    Ok(())
}

/// Apply a finished write: clear `running`, show the result notice, and bump
/// the repository generation so the current view's queries refresh.
pub fn finish_write(state: &mut GitWorkspaceState, completion: WriteCompletion, now: Instant) {
    state.op.running = false;
    match completion.result {
        Ok(()) => state.op.set_notice(true, completion.label, now),
        Err(error) => state.op.set_notice(false, error, now),
    }
    state.bump_generation();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git_workspace::state::{ChangesFilter, ViewState};
    use rex_explorer_core::git::repo::discover;
    use std::process::Command;

    fn git_available() -> bool {
        Command::new("git")
            .arg("--version")
            .output()
            .map(|out| out.status.success())
            .unwrap_or(false)
    }

    fn git_ok(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .current_dir(dir)
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "-c",
                "init.defaultBranch=main",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .expect("git spawns");
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn test_repo() -> (tempfile::TempDir, RepositoryContext) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("repo");
        std::fs::create_dir_all(&root).unwrap();
        git_ok(&root, &["init", "-q", "-b", "main"]);
        std::fs::write(root.join("a.txt"), "a\n").unwrap();
        git_ok(&root, &["add", "a.txt"]);
        git_ok(&root, &["commit", "-q", "-m", "init"]);
        let ctx = discover(&root).unwrap();
        (tmp, ctx)
    }

    fn test_state(ctx: RepositoryContext) -> GitWorkspaceState {
        GitWorkspaceState::with_view(
            ctx,
            ViewState::Changes {
                filter: ChangesFilter::All,
                selected: None,
                scroll: 0,
            },
        )
    }

    #[test]
    fn jobs_run_serially_and_second_window_lock_fails_visibly() {
        if !git_available() {
            return;
        }
        let (_tmp, ctx) = test_repo();
        let writer = GitWriter::spawn();
        std::fs::write(ctx.root.join("b.txt"), "b\n").unwrap();
        std::fs::write(ctx.root.join("c.txt"), "c\n").unwrap();
        assert!(writer.submit(WriteJob::Stage {
            repo: ctx.clone(),
            paths: vec![RepoPath::new("b.txt").unwrap()],
        }));
        assert!(writer.submit(WriteJob::Stage {
            repo: ctx.clone(),
            paths: vec![RepoPath::new("c.txt").unwrap()],
        }));
        let first = writer
            .recv_timeout(Duration::from_secs(5))
            .expect("first job completes");
        let second = writer
            .recv_timeout(Duration::from_secs(5))
            .expect("second job completes");
        assert!(first.result.is_ok(), "{first:?}");
        assert!(second.result.is_ok(), "{second:?}");
        let status = rex_explorer_core::git::status::status(&ctx).unwrap();
        assert_eq!(status.staged.len(), 2, "both files staged");

        // Another window holding the repository lock makes a write fail
        // visibly with the exact lock message.
        lock::ensure_private_dir(&socket::runtime_dir()).unwrap();
        let held = lock::acquire(&repo_lock_path(&ctx.root), Duration::from_millis(0)).unwrap();
        std::fs::write(ctx.root.join("d.txt"), "d\n").unwrap();
        assert!(writer.submit(WriteJob::Stage {
            repo: ctx.clone(),
            paths: vec![RepoPath::new("d.txt").unwrap()],
        }));
        let blocked = writer
            .recv_timeout(Duration::from_secs(5))
            .expect("blocked job completes");
        assert_eq!(
            blocked.result,
            Err(LOCK_HELD_MESSAGE.to_string()),
            "second window must get the visible lock error"
        );
        drop(held);
        let status = rex_explorer_core::git::status::status(&ctx).unwrap();
        assert!(
            !status
                .staged
                .iter()
                .any(|c| c.path == RepoPath::new("d.txt").unwrap()),
            "blocked write must not touch the index"
        );
    }

    #[test]
    fn writer_runs_commit_with_message_on_stdin() {
        if !git_available() {
            return;
        }
        let (_tmp, ctx) = test_repo();
        let writer = GitWriter::spawn();
        std::fs::write(ctx.root.join("a.txt"), "changed\n").unwrap();
        assert!(writer.submit(WriteJob::Stage {
            repo: ctx.clone(),
            paths: vec![RepoPath::new("a.txt").unwrap()],
        }));
        let staged = writer.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(staged.result.is_ok(), "{staged:?}");
        assert!(writer.submit(WriteJob::Commit {
            repo: ctx.clone(),
            message: "feat: writer commit\n".into(),
        }));
        let committed = writer.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(committed.result.is_ok(), "{committed:?}");
        let body = Command::new("git")
            .current_dir(&ctx.root)
            .args(["log", "-1", "--format=%s"])
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&body.stdout).trim(),
            "feat: writer commit"
        );
    }

    #[test]
    fn generation_bumps_after_write_and_busy_actions_are_refused() {
        let (_tmp, ctx) = test_repo();
        let mut state = test_state(ctx);
        let now = Instant::now();
        begin_write(&mut state, now).unwrap();
        assert!(state.op.running);
        // While a write runs, another write/dialog action is refused with a notice.
        let refused = refuse_if_busy(&mut state, now).expect("running write refuses");
        assert!(refused.contains("already running"), "{refused}");
        assert!(state.op.last_result.as_ref().is_some_and(|r| !r.ok));

        let before = state.generation;
        finish_write(
            &mut state,
            WriteCompletion {
                label: "staged 1 file(s)".into(),
                result: Ok(()),
            },
            now,
        );
        assert_eq!(state.generation, before + 1, "generation bumps after write");
        assert!(!state.op.running);
        assert!(state.op.last_result.as_ref().is_some_and(|r| r.ok));

        // An open dialog also refuses writes.
        state.op.dialog_open = true;
        assert!(begin_write(&mut state, now).is_err());
        assert!(!state.op.running, "refused write must not start");
        assert!(state.op.last_result.as_ref().is_some_and(|r| !r.ok));

        // The notice expires after 2.5 s.
        state.op.expire_notice(now + Duration::from_millis(2500));
        assert!(state.op.last_result.is_none());
    }
}
