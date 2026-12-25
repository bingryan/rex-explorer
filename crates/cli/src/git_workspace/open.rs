//! `rex-explorer git-workspace-open`: open or reuse the floating workspace
//! layer for a session and navigate it to the requested target.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::Serialize;
use serde_json::{Value, json};

use rex_explorer_core::git::ignore::{IgnoreKind, IgnoreTarget};
use rex_explorer_core::git::repo::{Oid, RepoPath, discover};

use super::branch_action::BranchAction;
use super::layer::{self, WORKSPACE_LABEL};
use super::render::SyncAction;
use super::socket;
use super::stash_action::StashAction;
use super::{
    OpenOptions, OpenSide, OpenView, OpenWorktreeAction, WorktreeOpen, validate_worktree_options,
};

#[derive(Debug, Serialize)]
pub struct OpenOutput {
    pub layer_id: String,
    pub block_id: String,
    pub created: bool,
}

struct Rex {
    bin: String,
}

impl Rex {
    fn new() -> Self {
        Self {
            bin: crate::panel::resolve_rex_bin(),
        }
    }

    fn call(&self, session_id: &str, method: &str, args: Value) -> Result<Value> {
        let out = Command::new(&self.bin)
            .args(["--autostart=false", "-s", session_id, "api", "call", method])
            .arg(args.to_string())
            .output()
            .with_context(|| format!("failed to run rex `{}`", self.bin))?;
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
        serde_json::from_slice(&out.stdout).with_context(|| format!("parsing {method} JSON output"))
    }
}

struct FoundLayer {
    layer_id: String,
    block_id: String,
}

/// A label match alone is not enough: a user block may carry the same label.
/// Only a block whose state file records this block id and window is ours.
fn is_workspace_block(block_id: &str, window_id: &str) -> bool {
    let Some(state) = socket::read_state_for_block(block_id) else {
        return false;
    };
    state.get("block_id").and_then(|v| v.as_str()) == Some(block_id)
        && state.get("window_id").and_then(|v| v.as_str()) == Some(window_id)
}

fn find_layer(view: &Value, label: &str) -> Option<FoundLayer> {
    let windows = view.get("windows")?.as_array()?;
    let active_id = view.get("active_window_id").and_then(|v| v.as_str());
    let window = active_id
        .and_then(|id| {
            windows
                .iter()
                .find(|window| window.get("window_id").and_then(|v| v.as_str()) == Some(id))
        })
        .or_else(|| windows.first())?;
    let window_id = window.get("window_id").and_then(|v| v.as_str());
    for layer in window.get("layers")?.as_array()? {
        if !super::is_floating_layer(layer) {
            continue;
        }
        let Some(layer_id) = layer.get("layer_id").and_then(|v| v.as_str()) else {
            continue;
        };
        let Some(blocks) = layer.get("blocks").and_then(|v| v.as_array()) else {
            continue;
        };
        for block in blocks {
            if block.get("label").and_then(|v| v.as_str()) == Some(label)
                && let Some(block_id) = block.get("block_id").and_then(|v| v.as_str())
                && window_id.is_some_and(|window_id| is_workspace_block(block_id, window_id))
            {
                return Some(FoundLayer {
                    layer_id: layer_id.to_string(),
                    block_id: block_id.to_string(),
                });
            }
        }
    }
    None
}

fn target_json(options: OpenOptions<'_>) -> Result<(Value, Option<Oid>, Option<RepoPath>)> {
    let OpenOptions {
        view,
        sha,
        file,
        side,
        worktree,
        branch,
        block,
    } = options;
    let validated_sha = sha.map(Oid::new).transpose()?;
    let validated_file = file.map(RepoPath::new).transpose()?;
    let target = match view {
        OpenView::Changes => json!({
            "kind": "changes",
            "file": validated_file.as_ref().map(|path| path.display_lossy()),
            "side": side.as_str(),
        }),
        OpenView::FileDiff => {
            let file = validated_file
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("--view file-diff requires --file"))?;
            json!({
                "kind": "file_diff",
                "file": file.display_lossy(),
                "side": side.as_str(),
            })
        }
        OpenView::Graph => {
            let mut target = json!({ "kind": "graph" });
            if let Some(sha) = &validated_sha {
                target["sha"] = json!(sha.as_str());
            }
            target
        }
        OpenView::Reflog => json!({ "kind": "reflog" }),
        OpenView::Commit => {
            let sha = validated_sha
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("--view commit requires --sha"))?;
            json!({ "kind": "commit", "sha": sha.as_str() })
        }
        OpenView::Worktrees => {
            let mut target = json!({ "kind": "worktrees" });
            if let Some(path) = worktree.path {
                if !path.is_absolute() {
                    bail!("worktree path must be absolute: {}", path.display());
                }
                target["path"] = json!(path.display().to_string());
            }
            if let Some(action) = worktree.action {
                target["action"] = json!(action.as_str());
            }
            target
        }
        OpenView::Checkout => {
            let branch = branch
                .map(str::trim)
                .filter(|branch| !branch.is_empty())
                .ok_or_else(|| anyhow::anyhow!("--view checkout requires --branch"))?;
            let mut target = json!({ "kind": "checkout_branch", "branch": branch });
            if let Some(sha) = &validated_sha {
                target["sha"] = json!(sha.as_str());
            }
            target
        }
        OpenView::SessionChanges => {
            let block = block
                .map(str::trim)
                .filter(|block| !block.is_empty())
                .ok_or_else(|| anyhow::anyhow!("--view session-changes requires --block"))?;
            json!({ "kind": "session_changes", "block": block })
        }
    };
    Ok((target, validated_sha, validated_file))
}

fn send_navigate(block_id: &str, request: &Value) -> Result<()> {
    let path = socket::socket_path(block_id);
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut stream = loop {
        match UnixStream::connect(&path) {
            Ok(stream) => break stream,
            Err(error) if Instant::now() < deadline => {
                let _ = error;
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(error) => {
                bail!(
                    "cannot reach the workspace socket {}: {error}",
                    path.display()
                );
            }
        }
    };
    socket::verify_peer(&stream).with_context(|| {
        format!(
            "refusing to talk to {}: socket peer is not the current user",
            path.display()
        )
    })?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    writeln!(stream, "{request}").context("sending navigate request")?;
    stream.flush().ok();
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader
        .read_line(&mut line)
        .context("reading workspace reply")?;
    let reply: Value = serde_json::from_str(line.trim()).context("parsing workspace reply")?;
    if reply.get("ok").and_then(|v| v.as_bool()) == Some(true) {
        Ok(())
    } else {
        bail!(
            "workspace refused navigate: {}",
            reply
                .get("error")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown error")
        )
    }
}

fn current_exe() -> String {
    std::env::current_exe()
        .map(|path| path.display().to_string())
        .unwrap_or_else(|_| "rex-explorer".to_string())
}

/// Open or reuse the workspace layer and return the result record.
pub fn open(
    session: &str,
    repo: &Path,
    view: OpenView,
    sha: Option<&str>,
    file: Option<&str>,
    side: OpenSide,
) -> Result<OpenOutput> {
    open_internal(
        session,
        repo,
        OpenOptions {
            view,
            sha,
            file,
            side,
            worktree: WorktreeOpen::default(),
            branch: None,
            block: None,
        },
        None,
        None,
    )
}

/// Open or reuse the workspace and route a sync action (fetch/pull/push)
/// to the pane. The sidebar never writes; the pane runs it through GitWriter.
pub fn open_sync(session: &str, repo: &Path, action: SyncAction) -> Result<OpenOutput> {
    open_internal(
        session,
        repo,
        OpenOptions {
            view: OpenView::Changes,
            sha: None,
            file: None,
            side: OpenSide::Unstaged,
            worktree: WorktreeOpen::default(),
            branch: None,
            block: None,
        },
        Some(action),
        None,
    )
}

/// Open or reuse the workspace and route a branch checkout to it.
pub fn open_checkout_branch(
    session: &str,
    repo: &Path,
    branch: &str,
    sha: Option<&str>,
) -> Result<OpenOutput> {
    open_internal(
        session,
        repo,
        OpenOptions {
            view: OpenView::Checkout,
            sha,
            file: None,
            side: OpenSide::Unstaged,
            worktree: WorktreeOpen::default(),
            branch: Some(branch),
            block: None,
        },
        None,
        None,
    )
}

/// Open the workspace Worktrees view with `path` selected and its Remove
/// confirmation started.
pub fn open_worktree_remove(session: &str, repo: &Path, path: &Path) -> Result<OpenOutput> {
    open_internal(
        session,
        repo,
        OpenOptions {
            view: OpenView::Worktrees,
            sha: None,
            file: None,
            side: OpenSide::Unstaged,
            worktree: WorktreeOpen {
                path: Some(path),
                action: Some(OpenWorktreeAction::Remove),
            },
            branch: None,
            block: None,
        },
        None,
        None,
    )
}

/// Open the workspace Worktrees view and start its New-worktree dialog chain.
pub fn open_new_worktree(session: &str, repo: &Path) -> Result<OpenOutput> {
    open_internal(
        session,
        repo,
        OpenOptions {
            view: OpenView::Worktrees,
            sha: None,
            file: None,
            side: OpenSide::Unstaged,
            worktree: WorktreeOpen {
                path: None,
                action: Some(OpenWorktreeAction::New),
            },
            branch: None,
            block: None,
        },
        None,
        None,
    )
}

/// Open or reuse the workspace on the Branch Compare view for `base` vs
/// `target` (the sidebar branch row menu).
pub fn open_branch_compare(
    session: &str,
    repo: &Path,
    base: &str,
    target: &str,
) -> Result<OpenOutput> {
    let base = base.trim();
    let target = target.trim();
    if base.is_empty() || target.is_empty() {
        bail!("branch comparison requires two refs");
    }
    open_internal(
        session,
        repo,
        OpenOptions {
            view: OpenView::Changes,
            sha: None,
            file: None,
            side: OpenSide::Unstaged,
            worktree: WorktreeOpen::default(),
            branch: None,
            block: None,
        },
        None,
        Some(json!({
            "kind": "branch_compare",
            "base": base,
            "target": target,
        })),
    )
}

/// Open or reuse the workspace on a stash entry's Stash Detail view.
pub fn open_stash(session: &str, repo: &Path, index: usize, sha: &str) -> Result<OpenOutput> {
    let sha = Oid::new(sha).map_err(|error| anyhow::anyhow!("invalid stash sha: {error}"))?;
    open_internal(
        session,
        repo,
        OpenOptions {
            view: OpenView::Changes,
            sha: None,
            file: None,
            side: OpenSide::Unstaged,
            worktree: WorktreeOpen::default(),
            branch: None,
            block: None,
        },
        None,
        Some(json!({
            "kind": "stash",
            "index": index,
            "sha": sha.as_str(),
        })),
    )
}

/// Open or reuse the workspace and route a stash action (apply, pop, drop,
/// branch) to the pane. The sidebar never writes.
pub fn open_stash_action(
    session: &str,
    repo: &Path,
    index: usize,
    sha: &str,
    action: StashAction,
) -> Result<OpenOutput> {
    let sha = Oid::new(sha).map_err(|error| anyhow::anyhow!("invalid stash sha: {error}"))?;
    open_internal(
        session,
        repo,
        OpenOptions {
            view: OpenView::Changes,
            sha: None,
            file: None,
            side: OpenSide::Unstaged,
            worktree: WorktreeOpen::default(),
            branch: None,
            block: None,
        },
        None,
        Some(action.target_json(index, &sha)),
    )
}

/// Open or reuse the workspace and route a tag action to it. The sidebar
/// never writes; the pane runs the tag dialogs and GitWriter jobs.
pub fn open_tag_action(
    session: &str,
    repo: &Path,
    name: &str,
    sha: &str,
    action: super::tag_action::TagAction,
) -> Result<OpenOutput> {
    let name = name.trim();
    if name.is_empty() {
        bail!("tag action requires a tag name");
    }
    let target = Oid::new(sha).map_err(|error| anyhow::anyhow!("invalid tag sha: {error}"))?;
    open_internal(
        session,
        repo,
        OpenOptions {
            view: OpenView::Changes,
            sha: None,
            file: None,
            side: OpenSide::Unstaged,
            worktree: WorktreeOpen::default(),
            branch: None,
            block: None,
        },
        None,
        Some(json!({
            "kind": "tag",
            "name": name,
            "sha": target.as_str(),
            "action": action.as_str(),
        })),
    )
}

/// Open or reuse the workspace and route an ignore-rule append to it. The
/// sidebar never writes `.gitignore` or `info/exclude` itself; the pane runs
/// the write under the repository lock and shows the notice.
pub fn open_add_ignore(
    session: &str,
    repo: &Path,
    path: &str,
    kind: IgnoreKind,
    target: IgnoreTarget,
) -> Result<OpenOutput> {
    let path = RepoPath::new(path).map_err(|error| anyhow::anyhow!("invalid path: {error}"))?;
    open_internal(
        session,
        repo,
        OpenOptions {
            view: OpenView::Changes,
            sha: None,
            file: None,
            side: OpenSide::Unstaged,
            worktree: WorktreeOpen::default(),
            branch: None,
            block: None,
        },
        None,
        Some(json!({
            "kind": "add_ignore",
            "path": path.display_lossy(),
            "pattern_kind": kind.as_str(),
            "target": target.as_str(),
        })),
    )
}

/// Open or reuse the workspace and route a branch-management action to it.
/// The sidebar never writes; the pane runs the dialogs and GitWriter jobs.
pub fn open_branch_action(session: &str, repo: &Path, action: BranchAction) -> Result<OpenOutput> {
    open_internal(
        session,
        repo,
        OpenOptions {
            view: OpenView::Changes,
            sha: None,
            file: None,
            side: OpenSide::Unstaged,
            worktree: WorktreeOpen::default(),
            branch: None,
            block: None,
        },
        None,
        Some(action.target_json()),
    )
}

fn open_internal(
    session: &str,
    repo: &Path,
    options: OpenOptions<'_>,
    sync: Option<SyncAction>,
    override_target: Option<Value>,
) -> Result<OpenOutput> {
    let OpenOptions {
        view,
        side,
        worktree,
        branch,
        block,
        ..
    } = options;
    if session.trim().is_empty() {
        bail!("git-workspace-open requires --session");
    }
    validate_worktree_options(view, worktree)?;
    let repo_ctx = discover(repo).context("discovering the repository")?;
    let root = repo_ctx.root.display().to_string();
    let (mut target, validated_sha, validated_file) = target_json(options)?;
    if let Some(action) = sync {
        target = json!({ "kind": "sync", "action": action.wire_name() });
    }
    let has_override = override_target.is_some();
    if let Some(override_target) = override_target {
        target = override_target;
    }
    let rex = Rex::new();

    let view_reply = rex.call(session, "session.view", json!({ "session_id": session }))?;
    let found = find_layer(&view_reply, WORKSPACE_LABEL);
    if let Some(found) = found {
        rex.call(
            session,
            "session.set_layer_state",
            json!({
                "session_id": session,
                "layer_id": found.layer_id,
                "state": "normal",
                "focus": true,
            }),
        )?;
        let request = json!({
            "v": 1,
            "op": "navigate",
            "repo_root": root,
            "target": target,
        });
        send_navigate(&found.block_id, &request)?;
        return Ok(OpenOutput {
            layer_id: found.layer_id,
            block_id: found.block_id,
            created: false,
        });
    }

    let windows = view_reply
        .get("windows")
        .and_then(|v| v.as_array())
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let active_id = view_reply.get("active_window_id").and_then(|v| v.as_str());
    let window_id = active_id
        .and_then(|id| {
            windows
                .iter()
                .find(|window| window.get("window_id").and_then(|v| v.as_str()) == Some(id))
        })
        .or_else(|| windows.first())
        .and_then(|window| window.get("window_id").and_then(|v| v.as_str()))
        .ok_or_else(|| anyhow::anyhow!("the session has no windows to open a layer in"))?;

    let bounds = layer::load_bounds(&layer::bounds_path(&crate::data_dir()))
        .unwrap_or_else(|| layer::default_bounds_for_window(&view_reply, window_id));
    let mut command = vec![
        current_exe(),
        "git-workspace".to_string(),
        "--session".to_string(),
        session.to_string(),
        "--repo".to_string(),
        root.clone(),
        "--view".to_string(),
        match view {
            OpenView::Changes => "changes",
            OpenView::FileDiff => "file-diff",
            OpenView::Graph => "graph",
            OpenView::Reflog => "reflog",
            OpenView::Commit => "commit",
            OpenView::Worktrees => "worktrees",
            OpenView::Checkout => "checkout",
            OpenView::SessionChanges => "session-changes",
        }
        .to_string(),
        "--side".to_string(),
        side.as_str().to_string(),
    ];
    if let Some(sha) = &validated_sha {
        command.push("--sha".to_string());
        command.push(sha.as_str().to_string());
    }
    if let Some(file) = &validated_file {
        command.push("--file".to_string());
        command.push(file.display_lossy());
    }
    if let Some(path) = worktree.path {
        command.push("--worktree".to_string());
        command.push(path.display().to_string());
        if let Some(action) = worktree.action {
            command.push("--worktree-action".to_string());
            command.push(action.as_str().to_string());
        }
    }
    if let Some(branch) = branch {
        command.push("--branch".to_string());
        command.push(branch.to_string());
    }
    if let Some(block) = block {
        command.push("--block".to_string());
        command.push(block.to_string());
    }
    let mut options = json!({
        "shell": "none",
        "command": command,
        "cwd": root,
    });
    if let Some(trace) = std::env::var_os(layer::DRAG_TRACE_ENV).filter(|value| !value.is_empty()) {
        let mut env = serde_json::Map::new();
        env.insert(
            layer::DRAG_TRACE_ENV.to_string(),
            json!(trace.to_string_lossy()),
        );
        options["env"] = Value::Object(env);
    }
    let reply = rex.call(
        session,
        "session.new_layer",
        json!({
            "session_id": session,
            "window_id": window_id,
            "bounds": bounds,
            "focus": true,
            "layout": {
                "block": {
                    "flavor": "com.superlogical.terminal.shell",
                    "label": WORKSPACE_LABEL,
                    "options": options,
                }
            }
        }),
    )?;
    let layer_id = reply
        .get("layer_id")
        .and_then(|v| v.as_str())
        .filter(|id| !id.is_empty())
        .ok_or_else(|| anyhow::anyhow!("session.new_layer returned no layer_id"))?
        .to_string();
    let block_id = reply
        .get("block_ids")
        .and_then(|v| v.as_array())
        .and_then(|ids| ids.first())
        .and_then(|v| v.as_str())
        .filter(|id| !id.is_empty())
        .ok_or_else(|| anyhow::anyhow!("session.new_layer returned no block_ids"))?
        .to_string();
    if let Err(error) = socket::write_owner_state(&block_id, window_id, &repo_ctx.root) {
        eprintln!("git-workspace-open: cannot record workspace owner state: {error}");
    }
    if sync.is_some() || has_override {
        let request = json!({
            "v": 1,
            "op": "navigate",
            "repo_root": root,
            "target": target,
        });
        send_navigate(&block_id, &request)?;
    }
    Ok(OpenOutput {
        layer_id,
        block_id,
        created: true,
    })
}

/// Run `git-workspace-open` and print the JSON document.
pub fn run(session: &str, repo: &Path, options: OpenOptions<'_>) -> Result<()> {
    let output = open_internal(session, repo, options, None, None)?;
    crate::output::print_json(&output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reflog_view_targets_the_reflog_kind() {
        let (target, sha, file) = target_json(OpenOptions {
            view: OpenView::Reflog,
            sha: None,
            file: None,
            side: OpenSide::Unstaged,
            worktree: WorktreeOpen::default(),
            branch: None,
            block: None,
        })
        .unwrap();
        assert_eq!(target, json!({ "kind": "reflog" }));
        assert!(sha.is_none());
        assert!(file.is_none());
    }
}
