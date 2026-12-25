//! Control socket and state file for the Git workspace pane (design §4.2).
//!
//! The socket accepts line-delimited JSON requests and replies with one JSON
//! line. The state file records what the pane shows so the sidebar can
//! highlight the matching row on its next tick.

use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::os::unix::io::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use rex_explorer_core::git::branch::BranchSource;
use rex_explorer_core::git::ignore::{IgnoreKind, IgnoreTarget};
use rex_explorer_core::git::repo::{Oid, RepoPath, RepositoryContext, discover};

use super::branch_action::BranchAction;
use super::render::SyncAction;
use super::stash_action::StashAction;
use super::state::{GitWorkspaceState, Side, ViewState};
use super::tag_action::TagAction;

/// Stable short hash for file names; keeps socket paths under `sun_path`.
fn short_hash(raw: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in raw.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// Per-user private runtime directory for sockets and state files:
/// `$XDG_RUNTIME_DIR/rex-explorer/` when set, else
/// `$TMPDIR/rex-explorer-<uid>/`.
pub fn runtime_dir() -> PathBuf {
    let uid = unsafe { libc::geteuid() };
    if let Some(xdg) = std::env::var_os("XDG_RUNTIME_DIR").filter(|value| !value.is_empty()) {
        return PathBuf::from(xdg).join("rex-explorer");
    }
    let tmp = std::env::var_os("TMPDIR")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    tmp.join(format!("rex-explorer-{uid}"))
}

/// Create or validate a private 0700 directory owned by the current user.
/// Refuses a symlink, a foreign owner, or any group/other permission bits.
pub fn ensure_private_dir(dir: &Path) -> std::io::Result<()> {
    let uid = unsafe { libc::geteuid() };
    match std::fs::symlink_metadata(dir) {
        Ok(meta) => {
            if !meta.is_dir() || meta.file_type().is_symlink() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    format!("{} is not a directory", dir.display()),
                ));
            }
            if meta.uid() != uid {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    format!("{} is owned by another user", dir.display()),
                ));
            }
            if meta.mode() & 0o077 != 0 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    format!("{} is accessible by group or other", dir.display()),
                ));
            }
            Ok(())
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            if let Some(parent) = dir.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let mut builder = std::fs::DirBuilder::new();
            builder.mode(0o700);
            match builder.create(dir) {
                Ok(()) => Ok(()),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    ensure_private_dir(dir)
                }
                Err(error) => Err(error),
            }
        }
        Err(error) => Err(error),
    }
}

fn ensure_runtime_dir() -> std::io::Result<PathBuf> {
    let dir = runtime_dir();
    ensure_private_dir(&dir)?;
    Ok(dir)
}

/// Prepare the parent of a socket/state path. Paths under the per-user
/// runtime directory must be private 0700; explicit test paths elsewhere
/// just need their parent directory to exist.
fn prepare_parent(path: &Path) -> std::io::Result<()> {
    let Some(parent) = path.parent() else {
        return Ok(());
    };
    let runtime = runtime_dir();
    if parent == runtime || parent.starts_with(&runtime) {
        ensure_private_dir(parent)
    } else {
        std::fs::create_dir_all(parent)
    }
}

/// Per-block control socket in the per-user runtime directory. The name is
/// hashed and short so the path stays under the `sun_path` limit.
pub fn socket_path(block_id: &str) -> PathBuf {
    socket_path_in(&runtime_dir(), block_id)
}

/// Control socket path under an explicit runtime directory (tests and helpers).
pub fn socket_path_in(dir: &Path, block_id: &str) -> PathBuf {
    dir.join(format!("g-{:016x}.sock", short_hash(block_id)))
}

/// Per-block state file in the per-user runtime directory (one workspace
/// layer per window, so identity is the block id, not the session).
pub fn state_path(block_id: &str) -> PathBuf {
    state_path_in(&runtime_dir(), block_id)
}

/// State file path under an explicit runtime directory (tests and helpers).
pub fn state_path_in(dir: &Path, block_id: &str) -> PathBuf {
    dir.join(format!("s-{:016x}.json", short_hash(block_id)))
}

/// Check the connecting peer's uid against the current user.
fn peer_is_same_user(stream: &UnixStream) -> bool {
    peer_uid(stream).is_ok_and(|uid| uid == unsafe { libc::geteuid() })
}

/// Client-side peer check: refuse a socket whose peer is not this user.
pub fn verify_peer(stream: &UnixStream) -> std::io::Result<()> {
    if peer_is_same_user(stream) {
        Ok(())
    } else {
        Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "socket peer is not the current user",
        ))
    }
}

#[cfg(target_os = "macos")]
fn peer_uid(stream: &UnixStream) -> std::io::Result<u32> {
    let mut uid: libc::uid_t = 0;
    let mut gid: libc::gid_t = 0;
    // SAFETY: `getpeereid` writes the two out-pointers for a valid fd.
    let rc = unsafe { libc::getpeereid(stream.as_raw_fd(), &mut uid, &mut gid) };
    if rc != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(uid)
}

#[cfg(target_os = "linux")]
fn peer_uid(stream: &UnixStream) -> std::io::Result<u32> {
    let mut cred: libc::ucred = unsafe { std::mem::zeroed() };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: `getsockopt` writes a `ucred` into the provided buffer.
    let rc = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut cred as *mut libc::ucred).cast(),
            &mut len,
        )
    };
    if rc != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(cred.uid)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn peer_uid(_stream: &UnixStream) -> std::io::Result<u32> {
    Ok(unsafe { libc::geteuid() })
}

/// Action the workspace should start for a navigated worktree row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorktreeTargetAction {
    Remove,
    New,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NavigateTarget {
    Changes {
        file: Option<RepoPath>,
        side: Side,
    },
    FileDiff {
        file: RepoPath,
        side: Side,
    },
    Graph {
        selected: Option<Oid>,
    },
    Commit {
        id: Oid,
    },
    CheckoutBranch {
        branch: String,
        oid: Option<Oid>,
    },
    Worktrees {
        path: Option<PathBuf>,
        action: Option<WorktreeTargetAction>,
    },
    Sync {
        action: SyncAction,
    },
    AddIgnore {
        path: RepoPath,
        kind: IgnoreKind,
        target: IgnoreTarget,
    },
    BranchCompare {
        base: String,
        target: String,
    },
    Branch {
        action: BranchAction,
    },
    Stash {
        index: usize,
        sha: Oid,
        action: Option<StashAction>,
    },
    Tag {
        name: String,
        target: Oid,
        action: TagAction,
    },
    Reflog {
        ref_name: String,
    },
    SessionChanges {
        block_id: String,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct NavigateRequest {
    pub repo: RepositoryContext,
    pub target: NavigateTarget,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ControlRequest {
    Navigate(NavigateRequest),
    Refresh,
}

fn parse_side(value: Option<&Value>) -> Result<Side, String> {
    match value {
        Some(Value::String(side)) if side == "staged" => Ok(Side::Staged),
        Some(Value::String(side)) if side == "unstaged" => Ok(Side::Unstaged),
        Some(Value::String(side)) => Err(format!("unknown side: {side}")),
        Some(_) => Err("target.side must be a string".to_string()),
        None => Ok(Side::Unstaged),
    }
}

/// Parse and validate one request line. Errors are human-readable reply text.
pub fn parse_request(line: &str) -> Result<ControlRequest, String> {
    let value: Value =
        serde_json::from_str(line.trim()).map_err(|error| format!("invalid JSON: {error}"))?;
    let object = value
        .as_object()
        .ok_or_else(|| "request must be a JSON object".to_string())?;
    let version = object
        .get("v")
        .and_then(|v| v.as_i64())
        .ok_or_else(|| "missing version".to_string())?;
    if version != 1 {
        return Err(format!("unsupported version: {version}"));
    }
    let op = object
        .get("op")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "missing op".to_string())?;
    match op {
        "refresh" => Ok(ControlRequest::Refresh),
        "navigate" => {
            let repo_root = object
                .get("repo_root")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "navigate requires repo_root".to_string())?;
            let path = Path::new(repo_root);
            if !path.is_absolute() {
                return Err(format!("repo_root must be absolute: {repo_root}"));
            }
            let repo = discover(path)
                .map_err(|error| format!("repo_root is not a git work tree: {error}"))?;
            let target = object
                .get("target")
                .ok_or_else(|| "navigate requires target".to_string())?;
            let target_object = target
                .as_object()
                .ok_or_else(|| "target must be an object".to_string())?;
            let kind = target_object
                .get("kind")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "target requires kind".to_string())?;
            let target = match kind {
                "changes" => {
                    let file = match target_object.get("file") {
                        Some(Value::String(file)) => {
                            Some(RepoPath::new(file).map_err(|error| error.to_string())?)
                        }
                        Some(Value::Null) | None => None,
                        Some(_) => return Err("target.file must be a string".to_string()),
                    };
                    let side = parse_side(target_object.get("side"))?;
                    NavigateTarget::Changes { file, side }
                }
                "file_diff" | "file-diff" => {
                    let file = match target_object.get("file") {
                        Some(Value::String(file)) => {
                            RepoPath::new(file).map_err(|error| error.to_string())?
                        }
                        _ => return Err("file_diff target requires file".to_string()),
                    };
                    let side = parse_side(target_object.get("side"))?;
                    NavigateTarget::FileDiff { file, side }
                }
                "graph" => {
                    let selected = match target_object.get("sha") {
                        Some(Value::String(sha)) => {
                            Some(Oid::new(sha).map_err(|error| error.to_string())?)
                        }
                        Some(Value::Null) | None => None,
                        Some(_) => return Err("target.sha must be a string".to_string()),
                    };
                    NavigateTarget::Graph { selected }
                }
                "commit" => {
                    let sha = target_object
                        .get("sha")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| "commit target requires sha".to_string())?;
                    let id = Oid::new(sha).map_err(|error| error.to_string())?;
                    NavigateTarget::Commit { id }
                }
                "checkout_branch" => {
                    let branch = target_object
                        .get("branch")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|branch| !branch.is_empty())
                        .ok_or_else(|| "checkout_branch target requires branch".to_string())?;
                    let oid = match target_object.get("sha") {
                        Some(Value::String(sha)) => {
                            Some(Oid::new(sha).map_err(|error| error.to_string())?)
                        }
                        Some(Value::Null) | None => None,
                        Some(_) => return Err("target.sha must be a string".to_string()),
                    };
                    NavigateTarget::CheckoutBranch {
                        branch: branch.to_string(),
                        oid,
                    }
                }
                "session_changes" | "session-changes" => {
                    let block = target_object
                        .get("block")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|block| !block.is_empty())
                        .ok_or_else(|| "session_changes target requires block".to_string())?;
                    NavigateTarget::SessionChanges {
                        block_id: block.to_string(),
                    }
                }
                "worktrees" => {
                    let path = match target_object.get("path") {
                        Some(Value::String(path)) => {
                            let candidate = Path::new(path);
                            if !candidate.is_absolute() {
                                return Err(format!("target.path must be absolute: {path}"));
                            }
                            Some(candidate.to_path_buf())
                        }
                        Some(Value::Null) | None => None,
                        Some(_) => return Err("target.path must be a string".to_string()),
                    };
                    let action = match target_object.get("action") {
                        Some(Value::String(action)) if action == "remove" => {
                            Some(WorktreeTargetAction::Remove)
                        }
                        Some(Value::String(action)) if action == "new" => {
                            Some(WorktreeTargetAction::New)
                        }
                        Some(Value::String(action)) => {
                            return Err(format!("unknown worktrees action: {action}"));
                        }
                        Some(Value::Null) | None => None,
                        Some(_) => return Err("target.action must be a string".to_string()),
                    };
                    match action {
                        Some(WorktreeTargetAction::Remove) if path.is_none() => {
                            return Err("worktrees remove action requires target.path".to_string());
                        }
                        Some(WorktreeTargetAction::New) if path.is_some() => {
                            return Err(
                                "worktrees new action does not take target.path".to_string()
                            );
                        }
                        _ => {}
                    }
                    NavigateTarget::Worktrees { path, action }
                }
                "sync" => {
                    let action = target_object
                        .get("action")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| "sync target requires action".to_string())?;
                    let action = SyncAction::from_wire(action)
                        .ok_or_else(|| format!("unknown sync action: {action}"))?;
                    NavigateTarget::Sync { action }
                }
                "add_ignore" | "add-ignore" => {
                    let path = target_object
                        .get("path")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| "add_ignore target requires path".to_string())?;
                    let path = RepoPath::new(path).map_err(|error| error.to_string())?;
                    let raw_kind = target_object
                        .get("pattern_kind")
                        .or_else(|| target_object.get("entry"))
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| "add_ignore target requires pattern_kind".to_string())?;
                    let kind = IgnoreKind::from_wire(raw_kind)
                        .ok_or_else(|| format!("unknown add_ignore pattern_kind: {raw_kind}"))?;
                    let raw_target = target_object
                        .get("target")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| "add_ignore target requires target".to_string())?;
                    let target = IgnoreTarget::from_wire(raw_target)
                        .ok_or_else(|| format!("unknown add_ignore target: {raw_target}"))?;
                    NavigateTarget::AddIgnore { path, kind, target }
                }
                "branch" | "branch_action" | "branch-action" => {
                    let action_name = target_object
                        .get("action")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| "branch target requires action".to_string())?;
                    let branch_field = |field: &str| -> Result<String, String> {
                        target_object
                            .get(field)
                            .and_then(|v| v.as_str())
                            .map(str::trim)
                            .filter(|value| !value.is_empty())
                            .map(str::to_string)
                            .ok_or_else(|| format!("branch {action_name} requires {field}"))
                    };
                    let action = match action_name {
                        "create" => {
                            let source = target_object
                                .get("source")
                                .and_then(|v| v.as_object())
                                .ok_or_else(|| "branch create requires source".to_string())?;
                            let kind = source
                                .get("kind")
                                .and_then(|v| v.as_str())
                                .ok_or_else(|| "branch create source requires kind".to_string())?;
                            let source = match kind {
                                "head" => BranchSource::Head,
                                "commit" => {
                                    let sha = source
                                        .get("sha")
                                        .and_then(|v| v.as_str())
                                        .ok_or_else(|| "commit source requires sha".to_string())?;
                                    BranchSource::Commit(
                                        Oid::new(sha).map_err(|error| error.to_string())?,
                                    )
                                }
                                "branch" => {
                                    let name = source
                                        .get("name")
                                        .and_then(|v| v.as_str())
                                        .map(str::trim)
                                        .filter(|value| !value.is_empty())
                                        .ok_or_else(|| "branch source requires name".to_string())?
                                        .to_string();
                                    let remote = match source.get("remote") {
                                        Some(Value::Bool(remote)) => *remote,
                                        None => false,
                                        Some(_) => {
                                            return Err("branch source remote must be a boolean"
                                                .to_string());
                                        }
                                    };
                                    if remote {
                                        BranchSource::RemoteBranch(name)
                                    } else {
                                        BranchSource::LocalBranch(name)
                                    }
                                }
                                other => {
                                    return Err(format!(
                                        "unknown branch create source kind: {other}"
                                    ));
                                }
                            };
                            BranchAction::Create { source }
                        }
                        "rename" => BranchAction::Rename {
                            branch: branch_field("branch")?,
                        },
                        "delete" => BranchAction::Delete {
                            branch: branch_field("branch")?,
                        },
                        "set_upstream" | "set-upstream" => BranchAction::SetUpstream {
                            branch: branch_field("branch")?,
                        },
                        "merge" => BranchAction::Merge {
                            branch: branch_field("branch")?,
                        },
                        "rebase" => BranchAction::Rebase {
                            onto: branch_field("onto")?,
                        },
                        other => return Err(format!("unknown branch action: {other}")),
                    };
                    NavigateTarget::Branch { action }
                }
                "stash" => {
                    let index = target_object
                        .get("index")
                        .and_then(|v| v.as_u64())
                        .ok_or_else(|| "stash target requires index".to_string())?;
                    let index = usize::try_from(index)
                        .map_err(|_| "stash target index is too large".to_string())?;
                    let sha = target_object
                        .get("sha")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| "stash target requires sha".to_string())?;
                    let sha = Oid::new(sha).map_err(|error| error.to_string())?;
                    let action = match target_object.get("action") {
                        Some(Value::String(action)) => Some(
                            StashAction::from_wire(action)
                                .ok_or_else(|| format!("unknown stash action: {action}"))?,
                        ),
                        Some(Value::Null) | None => None,
                        Some(_) => return Err("target.action must be a string".to_string()),
                    };
                    NavigateTarget::Stash { index, sha, action }
                }
                "tag" => {
                    let name = target_object
                        .get("name")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|value| !value.is_empty())
                        .ok_or_else(|| "tag target requires name".to_string())?;
                    let sha = target_object
                        .get("sha")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| "tag target requires sha".to_string())?;
                    let target = Oid::new(sha).map_err(|error| error.to_string())?;
                    let action = target_object
                        .get("action")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| "tag target requires action".to_string())?;
                    let action = TagAction::from_wire(action)
                        .ok_or_else(|| format!("unknown tag action: {action}"))?;
                    NavigateTarget::Tag {
                        name: name.to_string(),
                        target,
                        action,
                    }
                }
                "reflog" => {
                    let ref_name = match target_object.get("ref") {
                        Some(Value::String(raw)) => {
                            let raw = raw.trim();
                            if raw.is_empty() {
                                return Err("reflog target ref must not be empty".to_string());
                            }
                            raw.to_string()
                        }
                        Some(Value::Null) | None => "HEAD".to_string(),
                        Some(_) => return Err("target.ref must be a string".to_string()),
                    };
                    NavigateTarget::Reflog { ref_name }
                }
                "branch_compare" | "branch-compare" => {
                    let base = target_object
                        .get("base")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|value| !value.is_empty())
                        .ok_or_else(|| "branch_compare target requires base".to_string())?;
                    let target = target_object
                        .get("target")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|value| !value.is_empty())
                        .ok_or_else(|| "branch_compare target requires target".to_string())?;
                    NavigateTarget::BranchCompare {
                        base: base.to_string(),
                        target: target.to_string(),
                    }
                }
                other => return Err(format!("unknown target kind: {other}")),
            };
            Ok(ControlRequest::Navigate(NavigateRequest { repo, target }))
        }
        other => Err(format!("unknown op: {other}")),
    }
}

pub struct ControlMessage {
    pub request: ControlRequest,
    pub reply: mpsc::Sender<Result<(), String>>,
}

/// Maximum size of one line-delimited request.
pub const MAX_REQUEST_BYTES: usize = 64 * 1024;
/// A connection idle for this long is closed.
pub const CONNECTION_IDLE_TIMEOUT: Duration = Duration::from_secs(5);
/// Maximum concurrent control connections.
pub const MAX_CONNECTIONS: usize = 4;

/// Running socket listener. Dropping it stops the thread and removes the
/// socket file.
pub struct ControlServer {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
    path: PathBuf,
}

impl ControlServer {
    pub fn spawn(block_id: &str, sink: mpsc::Sender<ControlMessage>) -> std::io::Result<Self> {
        ensure_runtime_dir()?;
        Self::bind_at(socket_path(block_id), sink)
    }

    pub fn bind_at(path: PathBuf, sink: mpsc::Sender<ControlMessage>) -> std::io::Result<Self> {
        prepare_parent(&path)?;
        let _ = std::fs::remove_file(&path);
        // The runtime directory is already private 0700; never touch the
        // process-wide umask (concurrent git children inherit it). Restrict
        // the socket file itself right after bind.
        let listener = UnixListener::bind(&path)?;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
        listener.set_nonblocking(true)?;
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let active = Arc::new(AtomicUsize::new(0));
        let thread = std::thread::spawn(move || {
            while !thread_stop.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        if !peer_is_same_user(&stream) {
                            drop(stream);
                            continue;
                        }
                        if active.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECTIONS {
                            active.fetch_sub(1, Ordering::SeqCst);
                            drop(stream);
                            continue;
                        }
                        let connection_sink = sink.clone();
                        let connection_stop = Arc::clone(&thread_stop);
                        let guard = ActiveGuard(Arc::clone(&active));
                        std::thread::spawn(move || {
                            let _guard = guard;
                            let _ = stream.set_nonblocking(false);
                            let _ = stream.set_read_timeout(Some(Duration::from_millis(50)));
                            let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
                            handle_connection(stream, &connection_sink, &connection_stop);
                        });
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });
        Ok(Self {
            stop,
            thread: Some(thread),
            path,
        })
    }
}

impl Drop for ControlServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        let _ = std::fs::remove_file(&self.path);
    }
}

struct ActiveGuard(Arc<AtomicUsize>);

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

fn handle_connection(stream: UnixStream, sink: &mpsc::Sender<ControlMessage>, stop: &AtomicBool) {
    serve_connection(stream, sink, stop, CONNECTION_IDLE_TIMEOUT);
}

/// Read line-delimited requests, keeping partial lines across read timeouts.
/// A line over [`MAX_REQUEST_BYTES`] or an idle connection ends the stream.
fn serve_connection(
    mut stream: UnixStream,
    sink: &mpsc::Sender<ControlMessage>,
    stop: &AtomicBool,
    idle_timeout: Duration,
) {
    let _ = stream.set_read_timeout(Some(Duration::from_millis(50)));
    let mut buffer: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 4096];
    let mut last_activity = Instant::now();
    'read: loop {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        if last_activity.elapsed() >= idle_timeout {
            break;
        }
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                last_activity = Instant::now();
                buffer.extend_from_slice(&chunk[..n]);
                while let Some(pos) = buffer.iter().position(|byte| *byte == b'\n') {
                    let mut line_bytes: Vec<u8> = buffer.drain(..=pos).collect();
                    line_bytes.pop();
                    if line_bytes.last() == Some(&b'\r') {
                        line_bytes.pop();
                    }
                    if line_bytes.len() > MAX_REQUEST_BYTES {
                        let payload = json!({
                            "ok": false,
                            "error": format!("request exceeds {MAX_REQUEST_BYTES} bytes"),
                        });
                        let _ = writeln!(stream, "{payload}");
                        let _ = stream.flush();
                        break 'read;
                    }
                    let line = String::from_utf8_lossy(&line_bytes).into_owned();
                    if line.trim().is_empty() {
                        continue;
                    }
                    let reply = match parse_request(&line) {
                        Ok(request) => {
                            let navigate = matches!(request, ControlRequest::Navigate(_));
                            let (tx, rx) = mpsc::channel();
                            if sink.send(ControlMessage { request, reply: tx }).is_err() {
                                Err("workspace pane is not running".to_string())
                            } else if navigate {
                                // The pane may be busy loading a view; the
                                // navigate is queued in the channel and applied
                                // when the loop gets to it.
                                Ok(())
                            } else {
                                match rx.recv_timeout(Duration::from_secs(2)) {
                                    Ok(result) => result,
                                    Err(_) => Err("workspace pane did not answer".to_string()),
                                }
                            }
                        }
                        Err(error) => Err(error),
                    };
                    let payload = match reply {
                        Ok(()) => json!({"ok": true}),
                        Err(error) => json!({"ok": false, "error": error}),
                    };
                    if writeln!(stream, "{payload}").is_err() {
                        break 'read;
                    }
                    let _ = stream.flush();
                }
                if buffer.len() > MAX_REQUEST_BYTES {
                    let payload = json!({
                        "ok": false,
                        "error": format!("request exceeds {MAX_REQUEST_BYTES} bytes"),
                    });
                    let _ = writeln!(stream, "{payload}");
                    let _ = stream.flush();
                    break;
                }
            }
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock
                        | std::io::ErrorKind::TimedOut
                        | std::io::ErrorKind::Interrupted
                ) => {}
            Err(_) => break,
        }
    }
}

pub fn state_json(state: &GitWorkspaceState) -> Value {
    let (view, selected_sha, selected_file, selected_side) = match &state.view {
        ViewState::Changes { selected, .. } => {
            let selected_side = state
                .selected_change()
                .map(|row| row.side.as_str())
                .or_else(|| {
                    selected.as_ref().map(|(side, _)| match side {
                        Side::Staged => "staged",
                        Side::Unstaged => "unstaged",
                    })
                });
            (
                "changes",
                None,
                selected.as_ref().map(|(_, path)| path.display_lossy()),
                selected_side,
            )
        }
        ViewState::Graph { selected, .. } => (
            "graph",
            selected.as_ref().map(|oid| oid.as_str().to_string()),
            None,
            None,
        ),
        ViewState::Commit {
            id, selected_file, ..
        } => (
            "commit",
            Some(id.as_str().to_string()),
            selected_file.as_ref().map(|path| path.display_lossy()),
            None,
        ),
        ViewState::FileDiff { path, .. } => (
            "file_diff",
            None,
            Some(path.display_lossy()),
            state.file_diff_target().map(|(side, _)| side.as_str()),
        ),
        ViewState::Compare {
            commit, selected, ..
        } => (
            "compare",
            Some(commit.as_str().to_string()),
            selected
                .as_ref()
                .or_else(|| state.selected_compare_file().map(|c| &c.path))
                .map(|path| path.display_lossy()),
            None,
        ),
        ViewState::Worktrees { .. } => ("worktrees", None, None, None),
        ViewState::History { path, selected, .. } => (
            "history",
            selected.as_ref().map(|oid| oid.as_str().to_string()),
            Some(path.display_lossy()),
            None,
        ),
        ViewState::Blob { rev, path, .. } => (
            "blob",
            Some(rev.as_str().to_string()),
            Some(path.display_lossy()),
            None,
        ),
        ViewState::BranchCompare {
            base,
            target,
            selected_commit,
            ..
        } => (
            "branch_compare",
            selected_commit.as_ref().map(|oid| oid.as_str().to_string()),
            Some(format!("{base} ← {target}")),
            None,
        ),
        ViewState::Blame { path, rev, .. } => (
            "blame",
            rev.as_ref().map(|oid| oid.as_str().to_string()),
            Some(path.display_lossy()),
            None,
        ),
        ViewState::Stash { sha, selected, .. } => (
            "stash",
            Some(sha.as_str().to_string()),
            selected.as_ref().map(|(_, path)| path.display_lossy()),
            None,
        ),
        ViewState::Reflog { selected, .. } => (
            "reflog",
            selected
                .and_then(|index| state.reflog.entries.get(index))
                .map(|entry| entry.sha.as_str().to_string()),
            None,
            None,
        ),
        ViewState::SessionChanges {
            session_id,
            selected,
            ..
        } => (
            "session_changes",
            Some(session_id.clone()),
            selected
                .as_ref()
                .or_else(|| state.selected_session_file().map(|c| &c.path))
                .map(|path| path.display_lossy()),
            None,
        ),
    };
    json!({
        "repo_root": state.repo.root.display().to_string(),
        "view": view,
        "selected_sha": selected_sha,
        "selected_file": selected_file,
        "selected_side": selected_side,
        "generation": state.generation,
        "window_id": state.window_id,
        "block_id": state.block_id,
    })
}

fn write_private_json(path: &Path, payload: &str) -> std::io::Result<()> {
    prepare_parent(path)?;
    let unique = path.with_extension(format!(
        "{}.{}.tmp",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&unique)?;
        file.write_all(payload.as_bytes())?;
    }
    #[cfg(not(unix))]
    {
        std::fs::write(&unique, payload.as_bytes())?;
    }
    match std::fs::rename(&unique, path) {
        Ok(()) => Ok(()),
        Err(error) => {
            let _ = std::fs::remove_file(&unique);
            Err(error)
        }
    }
}

pub fn write_state_at(path: &Path, state: &GitWorkspaceState) -> std::io::Result<()> {
    write_private_json(path, &state_json(state).to_string())
}

pub fn write_state(block_id: &str, state: &GitWorkspaceState) -> std::io::Result<PathBuf> {
    ensure_runtime_dir()?;
    let path = state_path(block_id);
    write_state_at(&path, state)?;
    Ok(path)
}

/// Record that `block_id` in `window_id` is a rex-explorer workspace before
/// the pane process has written its full state (prevents duplicate opens).
pub fn write_owner_state(
    block_id: &str,
    window_id: &str,
    repo_root: &Path,
) -> std::io::Result<PathBuf> {
    write_owner_state_in(&runtime_dir(), block_id, window_id, repo_root)
}

/// Write the owner stub under an explicit runtime directory (tests and helpers).
pub fn write_owner_state_in(
    dir: &Path,
    block_id: &str,
    window_id: &str,
    repo_root: &Path,
) -> std::io::Result<PathBuf> {
    ensure_private_dir(dir)?;
    let path = state_path_in(dir, block_id);
    write_owner_state_at(&path, block_id, window_id, repo_root)?;
    Ok(path)
}

/// Write the owner stub unless the pane already wrote a state for this block.
/// A fast-starting pane may have published a newer generation/view first;
/// overwriting it would lose its window id and selected target.
fn write_owner_state_at(
    path: &Path,
    block_id: &str,
    window_id: &str,
    repo_root: &Path,
) -> std::io::Result<()> {
    if let Ok(raw) = std::fs::read_to_string(path)
        && let Ok(existing) = serde_json::from_str::<Value>(&raw)
        && existing.get("block_id").and_then(|v| v.as_str()) == Some(block_id)
    {
        return Ok(());
    }
    let payload = json!({
        "repo_root": repo_root.display().to_string(),
        "view": "changes",
        "selected_sha": null,
        "selected_file": null,
        "selected_side": null,
        "generation": 0,
        "window_id": window_id,
        "block_id": block_id,
    });
    write_private_json(path, &payload.to_string())
}

/// Read the state file of one workspace block.
pub fn read_state_for_block(block_id: &str) -> Option<Value> {
    let raw = std::fs::read_to_string(state_path(block_id)).ok()?;
    serde_json::from_str(&raw).ok()
}

/// Read the state file of the workspace in `window_id` (the sidebar's own
/// window). Scans the small per-user runtime directory.
pub fn state_for_window(window_id: &str) -> Option<Value> {
    state_for_window_in(&runtime_dir(), window_id)
}

fn state_for_window_in(dir: &Path, window_id: &str) -> Option<Value> {
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !name.starts_with("s-") || !name.ends_with(".json") {
            continue;
        }
        let Ok(raw) = std::fs::read_to_string(entry.path()) else {
            continue;
        };
        let Ok(value) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        if value.get("window_id").and_then(|v| v.as_str()) == Some(window_id) {
            return Some(value);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git_workspace::state::ChangesFilter;
    use rex_explorer_core::git::repo::Head;
    use std::io::{BufRead, BufReader};
    use std::process::Command;

    fn git_available() -> bool {
        Command::new("git")
            .arg("--version")
            .output()
            .map(|out| out.status.success())
            .unwrap_or(false)
    }

    fn init_repo(dir: &Path) {
        std::fs::create_dir_all(dir).unwrap();
        let out = Command::new("git")
            .current_dir(dir)
            .args(["init", "-q", "-b", "main"])
            .output()
            .expect("git spawns");
        assert!(out.status.success(), "git init failed: {out:?}");
    }

    fn repo_state(root: &Path) -> GitWorkspaceState {
        let repo = RepositoryContext {
            root: root.to_path_buf(),
            git_dir: root.join(".git"),
            head: Head::Branch("main".into()),
            upstream: None,
        };
        GitWorkspaceState::with_view(
            repo,
            ViewState::Changes {
                filter: ChangesFilter::All,
                selected: Some((Side::Unstaged, RepoPath::new("src/a.rs").unwrap())),
                scroll: 0,
            },
        )
    }

    #[test]
    fn socket_and_state_paths_are_safe_and_short() {
        let dir = runtime_dir();
        let uid = unsafe { libc::geteuid() };
        assert!(
            dir.to_string_lossy()
                .contains(&format!("rex-explorer-{uid}"))
                || dir.file_name().unwrap() == "rex-explorer",
            "runtime dir must be per-user: {}",
            dir.display()
        );
        let sock = socket_path("block:01a2919a-3fd9-79fa-9bcd-2a33bc4973ab");
        assert!(sock.starts_with(&dir));
        assert!(sock.to_string_lossy().len() < 100);
        assert!(
            sock.file_name()
                .unwrap()
                .to_string_lossy()
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.')
        );
        let state = state_path("block:01a2919a-3f70-74e9-8a08-8082cd86b110");
        assert!(state.starts_with(&dir));
        assert!(state.to_string_lossy().ends_with(".json"));
        assert_ne!(
            state_path("block:a"),
            state_path("block:b"),
            "state files are keyed by block, not session"
        );
        assert_ne!(
            socket_path("block:a"),
            socket_path("block:b"),
            "hashed names must not collide for distinct blocks"
        );
    }

    #[test]
    fn private_runtime_dir_is_created_0700_and_rejects_loose_or_foreign() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("rex-explorer-501");
        ensure_private_dir(&dir).unwrap();
        let mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);

        let loose = tmp.path().join("loose");
        std::fs::create_dir(&loose).unwrap();
        std::fs::set_permissions(&loose, std::fs::Permissions::from_mode(0o755)).unwrap();
        let err = ensure_private_dir(&loose).expect_err("0755 must be refused");
        assert!(err.to_string().contains("group or other"), "{err}");

        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(&dir, &link).unwrap();
        assert!(
            ensure_private_dir(&link).is_err(),
            "symlink must be refused"
        );

        let file = tmp.path().join("file");
        std::fs::write(&file, b"x").unwrap();
        assert!(ensure_private_dir(&file).is_err(), "file must be refused");
    }

    #[test]
    fn parses_valid_requests() {
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("repo");
        init_repo(&root);
        let root_str = root.to_str().unwrap();

        let refresh = parse_request(r#"{"v":1,"op":"refresh"}"#).unwrap();
        assert_eq!(refresh, ControlRequest::Refresh);

        let graph = parse_request(&format!(
            r#"{{"v":1,"op":"navigate","repo_root":{root_str:?},"target":{{"kind":"graph"}}}}"#
        ))
        .unwrap();
        match graph {
            ControlRequest::Navigate(nav) => {
                assert_eq!(nav.repo.root, root.canonicalize().unwrap());
                assert_eq!(nav.target, NavigateTarget::Graph { selected: None });
            }
            other => panic!("expected navigate, got {other:?}"),
        }

        let sync = parse_request(&format!(
            r#"{{"v":1,"op":"navigate","repo_root":{root_str:?},"target":{{"kind":"sync","action":"fetch"}}}}"#
        ))
        .unwrap();
        match sync {
            ControlRequest::Navigate(nav) => assert_eq!(
                nav.target,
                NavigateTarget::Sync {
                    action: SyncAction::Fetch
                }
            ),
            other => panic!("expected navigate, got {other:?}"),
        }

        let add_ignore = parse_request(&format!(
            r#"{{"v":1,"op":"navigate","repo_root":{root_str:?},"target":{{"kind":"add_ignore","path":"src/a.txt","pattern_kind":"extension","target":"exclude"}}}}"#
        ))
        .unwrap();
        match add_ignore {
            ControlRequest::Navigate(nav) => assert_eq!(
                nav.target,
                NavigateTarget::AddIgnore {
                    path: RepoPath::new("src/a.txt").unwrap(),
                    kind: IgnoreKind::Extension,
                    target: IgnoreTarget::InfoExclude,
                }
            ),
            other => panic!("expected navigate, got {other:?}"),
        }

        let sha = "0123456789abcdef0123456789abcdef01234567";
        let commit = parse_request(&format!(
            r#"{{"v":1,"op":"navigate","repo_root":{root_str:?},"target":{{"kind":"commit","sha":"{sha}"}}}}"#
        ))
        .unwrap();
        match commit {
            ControlRequest::Navigate(nav) => assert_eq!(
                nav.target,
                NavigateTarget::Commit {
                    id: Oid::new(sha).unwrap()
                }
            ),
            other => panic!("expected navigate, got {other:?}"),
        }

        let file_diff = parse_request(&format!(
            r#"{{"v":1,"op":"navigate","repo_root":{root_str:?},"target":{{"kind":"file_diff","file":"src/a.rs","side":"staged"}}}}"#
        ))
        .unwrap();
        match file_diff {
            ControlRequest::Navigate(nav) => assert_eq!(
                nav.target,
                NavigateTarget::FileDiff {
                    file: RepoPath::new("src/a.rs").unwrap(),
                    side: Side::Staged,
                }
            ),
            other => panic!("expected navigate, got {other:?}"),
        }

        let changes = parse_request(&format!(
            r#"{{"v":1,"op":"navigate","repo_root":{root_str:?},"target":{{"kind":"changes","file":"crates/core/src/git.rs","side":"staged"}}}}"#
        ))
        .unwrap();
        match changes {
            ControlRequest::Navigate(nav) => assert_eq!(
                nav.target,
                NavigateTarget::Changes {
                    file: Some(RepoPath::new("crates/core/src/git.rs").unwrap()),
                    side: Side::Staged,
                }
            ),
            other => panic!("expected navigate, got {other:?}"),
        }

        let worktree_path = tmp.path().join("repo-feature");
        let worktrees = parse_request(&format!(
            r#"{{"v":1,"op":"navigate","repo_root":{root_str:?},"target":{{"kind":"worktrees","path":{path:?},"action":"remove"}}}}"#,
            path = worktree_path.to_str().unwrap()
        ))
        .unwrap();
        match worktrees {
            ControlRequest::Navigate(nav) => assert_eq!(
                nav.target,
                NavigateTarget::Worktrees {
                    path: Some(worktree_path),
                    action: Some(WorktreeTargetAction::Remove),
                }
            ),
            other => panic!("expected navigate, got {other:?}"),
        }

        let plain_worktrees = parse_request(&format!(
            r#"{{"v":1,"op":"navigate","repo_root":{root_str:?},"target":{{"kind":"worktrees"}}}}"#
        ))
        .unwrap();
        match plain_worktrees {
            ControlRequest::Navigate(nav) => assert_eq!(
                nav.target,
                NavigateTarget::Worktrees {
                    path: None,
                    action: None,
                }
            ),
            other => panic!("expected navigate, got {other:?}"),
        }

        let new_worktree = parse_request(&format!(
            r#"{{"v":1,"op":"navigate","repo_root":{root_str:?},"target":{{"kind":"worktrees","action":"new"}}}}"#
        ))
        .unwrap();
        match new_worktree {
            ControlRequest::Navigate(nav) => assert_eq!(
                nav.target,
                NavigateTarget::Worktrees {
                    path: None,
                    action: Some(WorktreeTargetAction::New),
                }
            ),
            other => panic!("expected navigate, got {other:?}"),
        }
    }

    #[test]
    fn rejects_invalid_requests() {
        let relative = parse_request(
            r#"{"v":1,"op":"navigate","repo_root":"relative/path","target":{"kind":"graph"}}"#,
        )
        .expect_err("relative repo_root");
        assert!(relative.contains("absolute"), "{relative}");

        let bad_version = parse_request(r#"{"v":2,"op":"refresh"}"#).expect_err("version");
        assert!(bad_version.contains("version"), "{bad_version}");

        let bad_op = parse_request(r#"{"v":1,"op":"wat"}"#).expect_err("op");
        assert!(bad_op.contains("op"), "{bad_op}");

        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("repo");
        init_repo(&root);
        let root_str = root.to_str().unwrap();

        let non_repo = parse_request(&format!(
            r#"{{"v":1,"op":"navigate","repo_root":{plain:?},"target":{{"kind":"graph"}}}}"#,
            plain = tmp.path().join("plain").to_str().unwrap()
        ))
        .expect_err("non-repo");
        assert!(non_repo.contains("work tree"), "{non_repo}");

        let bad_sha = parse_request(&format!(
            r#"{{"v":1,"op":"navigate","repo_root":{root_str:?},"target":{{"kind":"commit","sha":"abc"}}}}"#
        ))
        .expect_err("bad sha");
        assert!(bad_sha.contains("40-hex"), "{bad_sha}");

        let bad_file = parse_request(&format!(
            r#"{{"v":1,"op":"navigate","repo_root":{root_str:?},"target":{{"kind":"changes","file":"../secret"}}}}"#
        ))
        .expect_err("bad file");
        assert!(bad_file.contains("escapes"), "{bad_file}");

        let bad_kind = parse_request(&format!(
            r#"{{"v":1,"op":"navigate","repo_root":{root_str:?},"target":{{"kind":"other"}}}}"#
        ))
        .expect_err("bad target kind");
        assert!(bad_kind.contains("target kind"), "{bad_kind}");

        let bad_ignore_path = parse_request(&format!(
            r#"{{"v":1,"op":"navigate","repo_root":{root_str:?},"target":{{"kind":"add_ignore","path":"../secret","pattern_kind":"file","target":"gitignore"}}}}"#
        ))
        .expect_err("bad ignore path");
        assert!(bad_ignore_path.contains("escapes"), "{bad_ignore_path}");

        let bad_ignore_kind = parse_request(&format!(
            r#"{{"v":1,"op":"navigate","repo_root":{root_str:?},"target":{{"kind":"add_ignore","path":"a.txt","pattern_kind":"glob","target":"gitignore"}}}}"#
        ))
        .expect_err("bad ignore kind");
        assert!(
            bad_ignore_kind.contains("pattern_kind"),
            "{bad_ignore_kind}"
        );

        let bad_ignore_target = parse_request(&format!(
            r#"{{"v":1,"op":"navigate","repo_root":{root_str:?},"target":{{"kind":"add_ignore","path":"a.txt","pattern_kind":"file","target":"global"}}}}"#
        ))
        .expect_err("bad ignore target");
        assert!(
            bad_ignore_target.contains("add_ignore target"),
            "{bad_ignore_target}"
        );

        let relative_worktree = parse_request(&format!(
            r#"{{"v":1,"op":"navigate","repo_root":{root_str:?},"target":{{"kind":"worktrees","path":"relative/wt"}}}}"#
        ))
        .expect_err("relative worktree path");
        assert!(
            relative_worktree.contains("target.path must be absolute"),
            "{relative_worktree}"
        );

        let bad_action = parse_request(&format!(
            r#"{{"v":1,"op":"navigate","repo_root":{root_str:?},"target":{{"kind":"worktrees","path":"/tmp/wt","action":"explode"}}}}"#
        ))
        .expect_err("unknown action");
        assert!(
            bad_action.contains("unknown worktrees action"),
            "{bad_action}"
        );

        let action_without_path = parse_request(&format!(
            r#"{{"v":1,"op":"navigate","repo_root":{root_str:?},"target":{{"kind":"worktrees","action":"remove"}}}}"#
        ))
        .expect_err("action without path");
        assert!(
            action_without_path.contains("requires target.path"),
            "{action_without_path}"
        );

        let new_with_path = parse_request(&format!(
            r#"{{"v":1,"op":"navigate","repo_root":{root_str:?},"target":{{"kind":"worktrees","path":"/tmp/wt","action":"new"}}}}"#
        ))
        .expect_err("new action with path");
        assert!(
            new_with_path.contains("does not take target.path"),
            "{new_with_path}"
        );
    }

    #[test]
    fn socket_answers_lines_and_is_private() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("repo");
        init_repo(&root);
        let root_str = root.to_str().unwrap();
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = PathBuf::from("/tmp").join(format!(
            "rex-explorer-git-test-{}-{unique}.sock",
            std::process::id()
        ));
        let (tx, rx) = mpsc::channel::<ControlMessage>();
        let server = ControlServer::bind_at(path.clone(), tx).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "socket must be private");
        }
        let mut stream = UnixStream::connect(&path).unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());

        let valid = format!(
            r#"{{"v":1,"op":"navigate","repo_root":{root_str:?},"target":{{"kind":"graph"}}}}"#
        );
        writeln!(stream, "{valid}").unwrap();
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        assert_eq!(
            line.trim(),
            r#"{"ok":true}"#,
            "navigate replies immediately while the request is queued"
        );
        let message = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(matches!(message.request, ControlRequest::Navigate(_)));
        let _ = message.reply.send(Ok(()));

        writeln!(stream, r#"{{"v":9,"op":"refresh"}}"#).unwrap();
        line.clear();
        reader.read_line(&mut line).unwrap();
        let reply: Value = serde_json::from_str(line.trim()).unwrap();
        assert_eq!(reply["ok"], false);
        assert!(
            reply["error"].as_str().unwrap().contains("version"),
            "{reply}"
        );

        drop(server);
        assert!(!path.exists(), "socket file is removed on drop");
    }

    #[test]
    fn state_file_is_private_and_has_the_expected_shape() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("repo");
        let state = repo_state(&root);
        let path = tmp.path().join("state.json");
        write_state_at(&path, &state).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "state file must be private");
        }
        let value: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(value["repo_root"], root.display().to_string());
        assert_eq!(value["view"], "changes");
        assert!(value["selected_sha"].is_null());
        assert_eq!(value["selected_file"], "src/a.rs");
        assert_eq!(value["selected_side"], "unstaged");
        assert_eq!(value["generation"], 0);
        assert!(value["window_id"].is_null());
        assert!(value["block_id"].is_null());

        let mut owner_state = state.clone();
        owner_state.window_id = Some("window:w1".into());
        owner_state.block_id = Some("block:git".into());
        let isolated = tempfile::tempdir().unwrap();
        let path = isolated.path().join("s-git.json");
        write_state_at(&path, &owner_state).unwrap();
        assert_eq!(
            state_for_window_in(isolated.path(), "window:w1").unwrap()["block_id"],
            "block:git"
        );
        assert!(state_for_window_in(isolated.path(), "window:other").is_none());

        let owner_path = write_owner_state("block:git", "window:w1", &root).unwrap();
        let read = read_state_for_block("block:git").expect("state readable by block");
        assert_eq!(read["window_id"], "window:w1");
        assert_eq!(read["block_id"], "block:git");
        let _ = std::fs::remove_file(owner_path);

        let mut commit_state = state.clone();
        commit_state.view = ViewState::Commit {
            id: Oid::new("0123456789abcdef0123456789abcdef01234567").unwrap(),
            selected_file: Some(RepoPath::new("a.txt").unwrap()),
            scroll: 0,
        };
        commit_state.generation = 4;
        let value = state_json(&commit_state);
        assert_eq!(value["view"], "commit");
        assert_eq!(
            value["selected_sha"],
            "0123456789abcdef0123456789abcdef01234567"
        );
        assert_eq!(value["selected_file"], "a.txt");
        assert_eq!(value["generation"], 4);
    }

    #[test]
    fn state_json_reports_the_resolved_changes_side() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("repo");
        let mut state = repo_state(&root);
        state.view = ViewState::Changes {
            filter: ChangesFilter::All,
            selected: Some((Side::Unstaged, RepoPath::new("conflict.txt").unwrap())),
            scroll: 0,
        };
        state.changes.status = Some(rex_explorer_core::git::status::GitStatus {
            staged: vec![],
            unstaged: vec![],
            untracked: vec![],
            conflicted: vec![RepoPath::new("conflict.txt").unwrap()],
        });
        assert_eq!(state_json(&state)["selected_side"], "conflicted");
    }

    #[test]
    fn owner_state_does_not_overwrite_a_newer_pane_state() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("s-owner.json");
        let root = tmp.path().join("repo");
        write_owner_state_at(&path, "block:git", "window:w1", &root).unwrap();
        let value: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(value["window_id"], "window:w1");
        assert_eq!(value["block_id"], "block:git");
        assert_eq!(value["generation"], 0);

        // The pane publishes a newer generation/view; the owner keeps it.
        let mut pane = repo_state(&root);
        pane.window_id = Some("window:w1".into());
        pane.block_id = Some("block:git".into());
        pane.generation = 7;
        pane.view = ViewState::Graph {
            selected: Some(Oid::new(&"a".repeat(40)).unwrap()),
            top: 0,
        };
        write_state_at(&path, &pane).unwrap();
        write_owner_state_at(&path, "block:git", "window:w1", &root).unwrap();
        let value: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(value["view"], "graph");
        assert_eq!(value["generation"], 7);
        assert_eq!(value["selected_sha"], "a".repeat(40));
        assert_eq!(value["window_id"], "window:w1");
    }

    #[test]
    fn partial_request_survives_read_timeouts() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("split.sock");
        let (tx, rx) = mpsc::channel::<ControlMessage>();
        let server = ControlServer::bind_at(path.clone(), tx).unwrap();
        let mut stream = UnixStream::connect(&path).unwrap();
        let request = r#"{"v":1,"op":"refresh"}"#;
        let (first, second) = request.split_at(request.len() / 2);
        stream.write_all(first.as_bytes()).unwrap();
        stream.flush().unwrap();
        // Several 50 ms read timeouts pass before the rest of the line.
        std::thread::sleep(Duration::from_millis(200));
        stream.write_all(second.as_bytes()).unwrap();
        stream.write_all(b"\n").unwrap();
        stream.flush().unwrap();
        let message = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("request split across timeouts must be parsed");
        assert_eq!(message.request, ControlRequest::Refresh);
        message.reply.send(Ok(())).unwrap();
        let mut reader = std::io::BufReader::new(stream);
        let mut line = String::new();
        std::io::BufRead::read_line(&mut reader, &mut line).unwrap();
        assert_eq!(line.trim(), r#"{"ok":true}"#);
        drop(server);
    }

    #[test]
    fn oversized_request_is_rejected_and_connection_closed() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("big.sock");
        let (tx, rx) = mpsc::channel::<ControlMessage>();
        let server = ControlServer::bind_at(path.clone(), tx).unwrap();
        let mut stream = UnixStream::connect(&path).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut payload = vec![b' '; MAX_REQUEST_BYTES + 1];
        payload.extend_from_slice(b"\n");
        let _ = stream.write_all(&payload);
        let _ = stream.flush();
        let mut reply = String::new();
        let _ = stream.read_to_string(&mut reply);
        assert!(
            reply.contains("request exceeds"),
            "expected size error, got {reply:?}"
        );
        assert!(
            rx.recv_timeout(Duration::from_millis(100)).is_err(),
            "oversized request must not reach the pane"
        );
        drop(server);
    }

    #[test]
    fn idle_connection_is_closed() {
        let (server_end, mut client_end) = UnixStream::pair().unwrap();
        let (tx, _rx) = mpsc::channel::<ControlMessage>();
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let thread = std::thread::spawn(move || {
            serve_connection(server_end, &tx, &thread_stop, Duration::from_millis(120));
        });
        client_end
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut buf = [0u8; 1];
        let n = client_end.read(&mut buf).unwrap_or(0);
        assert_eq!(n, 0, "idle connection must be closed (EOF)");
        stop.store(true, Ordering::Relaxed);
        thread.join().unwrap();
    }

    #[test]
    fn concurrent_connections_are_capped() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("cap.sock");
        let (tx, _rx) = mpsc::channel::<ControlMessage>();
        let server = ControlServer::bind_at(path.clone(), tx).unwrap();
        let mut held = Vec::new();
        for _ in 0..MAX_CONNECTIONS {
            held.push(UnixStream::connect(&path).unwrap());
        }
        // Let the accept loop pick up all four.
        std::thread::sleep(Duration::from_millis(150));
        let mut extra = UnixStream::connect(&path).unwrap();
        extra
            .set_read_timeout(Some(Duration::from_secs(1)))
            .unwrap();
        let mut buf = [0u8; 1];
        let n = extra.read(&mut buf).unwrap_or(0);
        assert_eq!(n, 0, "fifth connection must be dropped");
        drop(held);
        drop(server);
    }

    #[test]
    fn parses_branch_compare_target_and_rejects_empty_refs() {
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("repo");
        init_repo(&root);
        let root_str = root.to_str().unwrap();
        let parsed = parse_request(&format!(
            r#"{{"v":1,"op":"navigate","repo_root":{root_str:?},"target":{{"kind":"branch_compare","base":"main","target":"feature"}}}}"#
        ))
        .unwrap();
        match parsed {
            ControlRequest::Navigate(nav) => assert_eq!(
                nav.target,
                NavigateTarget::BranchCompare {
                    base: "main".to_string(),
                    target: "feature".to_string(),
                }
            ),
            other => panic!("expected navigate, got {other:?}"),
        }
        let missing = parse_request(&format!(
            r#"{{"v":1,"op":"navigate","repo_root":{root_str:?},"target":{{"kind":"branch_compare","base":"main"}}}}"#
        ));
        assert!(missing.is_err());
        let empty = parse_request(&format!(
            r#"{{"v":1,"op":"navigate","repo_root":{root_str:?},"target":{{"kind":"branch_compare","base":"  ","target":"feature"}}}}"#
        ));
        assert!(empty.is_err());
    }

    #[test]
    fn parses_branch_action_targets_and_rejects_bad_shapes() {
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("repo");
        init_repo(&root);
        let root_str = root.to_str().unwrap();
        let parse = |target: &str| {
            parse_request(&format!(
                r#"{{"v":1,"op":"navigate","repo_root":{root_str:?},"target":{target}}}"#
            ))
        };
        let expect_action = |target: &str| match parse(target).unwrap() {
            ControlRequest::Navigate(nav) => match nav.target {
                NavigateTarget::Branch { action } => action,
                other => panic!("expected branch target, got {other:?}"),
            },
            other => panic!("expected navigate, got {other:?}"),
        };
        assert_eq!(
            expect_action(r#"{"kind":"branch","action":"create","source":{"kind":"head"}}"#),
            BranchAction::Create {
                source: BranchSource::Head
            }
        );
        let sha = "a".repeat(40);
        assert_eq!(
            expect_action(&format!(
                r#"{{"kind":"branch","action":"create","source":{{"kind":"commit","sha":"{sha}"}}}}"#
            )),
            BranchAction::Create {
                source: BranchSource::Commit(Oid::new(&sha).unwrap())
            }
        );
        assert_eq!(
            expect_action(
                r#"{"kind":"branch","action":"create","source":{"kind":"branch","name":"origin/main","remote":true}}"#
            ),
            BranchAction::Create {
                source: BranchSource::RemoteBranch("origin/main".into())
            }
        );
        assert_eq!(
            expect_action(r#"{"kind":"branch","action":"rename","branch":"feat"}"#),
            BranchAction::Rename {
                branch: "feat".into()
            }
        );
        assert_eq!(
            expect_action(r#"{"kind":"branch","action":"delete","branch":"feat"}"#),
            BranchAction::Delete {
                branch: "feat".into()
            }
        );
        assert_eq!(
            expect_action(r#"{"kind":"branch","action":"set_upstream","branch":"feat"}"#),
            BranchAction::SetUpstream {
                branch: "feat".into()
            }
        );
        assert_eq!(
            expect_action(r#"{"kind":"branch","action":"merge","branch":"feat"}"#),
            BranchAction::Merge {
                branch: "feat".into()
            }
        );
        assert_eq!(
            expect_action(r#"{"kind":"branch","action":"rebase","onto":"main"}"#),
            BranchAction::Rebase {
                onto: "main".into()
            }
        );

        for bad in [
            r#"{"kind":"branch"}"#,
            r#"{"kind":"branch","action":"rename"}"#,
            r#"{"kind":"branch","action":"create"}"#,
            r#"{"kind":"branch","action":"create","source":{"kind":"commit"}}"#,
            r#"{"kind":"branch","action":"create","source":{"kind":"branch","name":"","remote":false}}"#,
            r#"{"kind":"branch","action":"create","source":{"kind":"branch","name":"x","remote":"no"}}"#,
            r#"{"kind":"branch","action":"unknown","branch":"x"}"#,
            r#"{"kind":"branch","action":"rebase"}"#,
        ] {
            assert!(parse(bad).is_err(), "must reject {bad}");
        }
    }

    #[test]
    fn parses_stash_targets_and_rejects_bad_shapes() {
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("repo");
        init_repo(&root);
        let root_str = root.to_str().unwrap();
        let parse = |target: &str| {
            parse_request(&format!(
                r#"{{"v":1,"op":"navigate","repo_root":{root_str:?},"target":{target}}}"#
            ))
        };
        let sha = "a".repeat(40);
        let expect_stash = |target: &str| match parse(target).unwrap() {
            ControlRequest::Navigate(nav) => match nav.target {
                NavigateTarget::Stash { index, sha, action } => (index, sha, action),
                other => panic!("expected stash target, got {other:?}"),
            },
            other => panic!("expected navigate, got {other:?}"),
        };
        assert_eq!(
            expect_stash(&format!(r#"{{"kind":"stash","index":2,"sha":"{sha}"}}"#)),
            (2, Oid::new(&sha).unwrap(), None)
        );
        assert_eq!(
            expect_stash(&format!(
                r#"{{"kind":"stash","index":0,"sha":"{sha}","action":"drop"}}"#
            )),
            (0, Oid::new(&sha).unwrap(), Some(StashAction::Drop))
        );
        for action in ["apply", "pop", "branch"] {
            let (_, _, parsed) = expect_stash(&format!(
                r#"{{"kind":"stash","index":1,"sha":"{sha}","action":"{action}"}}"#
            ));
            assert_eq!(parsed, StashAction::from_wire(action));
        }
        for bad in [
            r#"{"kind":"stash"}"#.to_string(),
            r#"{"kind":"stash","index":0}"#.to_string(),
            format!(r#"{{"kind":"stash","index":-1,"sha":"{sha}"}}"#),
            r#"{"kind":"stash","index":0,"sha":"abc"}"#.to_string(),
            format!(r#"{{"kind":"stash","index":0,"sha":"{sha}","action":"explode"}}"#),
            format!(r#"{{"kind":"stash","index":0,"sha":"{sha}","action":3}}"#),
        ] {
            assert!(parse(&bad).is_err(), "must reject {bad}");
        }
    }
    #[test]
    fn parses_tag_targets_and_rejects_bad_shapes() {
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("repo");
        init_repo(&root);
        let root_str = root.to_str().unwrap();
        let parse = |target: &str| {
            parse_request(&format!(
                r#"{{"v":1,"op":"navigate","repo_root":{root_str:?},"target":{target}}}"#
            ))
        };
        let sha = "a".repeat(40);
        let target = Oid::new(&sha).unwrap();
        for action in [TagAction::Push, TagAction::Delete] {
            match parse(&format!(
                r#"{{"kind":"tag","name":"v1.0","sha":"{sha}","action":"{}"}}"#,
                action.as_str()
            ))
            .unwrap()
            {
                ControlRequest::Navigate(nav) => assert_eq!(
                    nav.target,
                    NavigateTarget::Tag {
                        name: "v1.0".to_string(),
                        target: target.clone(),
                        action,
                    }
                ),
                other => panic!("expected navigate, got {other:?}"),
            }
        }
        for bad in [
            format!(r#"{{"kind":"tag","sha":"{sha}","action":"push"}}"#),
            r#"{"kind":"tag","name":"v1.0","action":"push"}"#.to_string(),
            r#"{"kind":"tag","name":"v1.0","sha":"abc","action":"push"}"#.to_string(),
            format!(r#"{{"kind":"tag","name":"v1.0","sha":"{sha}"}}"#),
            format!(r#"{{"kind":"tag","name":"v1.0","sha":"{sha}","action":"explode"}}"#),
            format!(r#"{{"kind":"tag","name":"  ","sha":"{sha}","action":"push"}}"#),
        ] {
            assert!(parse(&bad).is_err(), "must reject {bad}");
        }
    }

    #[test]
    fn parses_reflog_targets_and_reports_reflog_view_state() {
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("repo");
        init_repo(&root);
        let root_str = root.to_str().unwrap();
        let parse = |target: &str| {
            parse_request(&format!(
                r#"{{"v":1,"op":"navigate","repo_root":{root_str:?},"target":{target}}}"#
            ))
        };
        match parse(r#"{"kind":"reflog"}"#).unwrap() {
            ControlRequest::Navigate(nav) => assert_eq!(
                nav.target,
                NavigateTarget::Reflog {
                    ref_name: "HEAD".to_string()
                }
            ),
            other => panic!("expected navigate, got {other:?}"),
        }
        match parse(r#"{"kind":"reflog","ref":"refs/heads/main"}"#).unwrap() {
            ControlRequest::Navigate(nav) => assert_eq!(
                nav.target,
                NavigateTarget::Reflog {
                    ref_name: "refs/heads/main".to_string()
                }
            ),
            other => panic!("expected navigate, got {other:?}"),
        }
        for bad in [
            r#"{"kind":"reflog","ref":""}"#,
            r#"{"kind":"reflog","ref":3}"#,
        ] {
            assert!(parse(bad).is_err(), "must reject {bad}");
        }

        let mut state = repo_state(&root);
        state.view = ViewState::Reflog {
            ref_name: "refs/heads/main".to_string(),
            selected: None,
            scroll: 0,
        };
        let value = state_json(&state);
        assert_eq!(value["view"], "reflog");
        assert!(value["selected_sha"].is_null());
    }
}
