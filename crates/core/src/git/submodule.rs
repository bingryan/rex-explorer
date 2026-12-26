//! Read-only submodule (gitlink) status.
//!
//! The probe never runs `submodule update`, `init`, `sync`, `foreach`, or any
//! network command. It reads gitlinks from the index, names/URLs from the
//! work tree's `.gitmodules`, and probes initialized submodule work trees
//! with bounded per-command timeouts under one shared overall budget.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use super::error::GitError;
use super::exec::{GitCommand, TIMEOUT_QUERY, sanitize_remote_urls};
use super::repo::{Oid, RepositoryContext};

/// Overall time budget for one submodule status collection.
pub const SUBMODULE_STATUS_BUDGET: Duration = Duration::from_secs(5);
/// Maximum nesting depth of submodules inspected (top-level rows are depth 1).
pub const MAX_SUBMODULE_DEPTH: u8 = 3;
/// Maximum number of submodule entries returned.
pub const MAX_SUBMODULE_ENTRIES: usize = 200;

/// State of one submodule entry relative to the superproject's recorded
/// gitlink commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubmoduleState {
    /// Not checked out (no `.git` entry / module dir), or HEAD unavailable.
    Uninitialized,
    /// Checked-out HEAD matches the recorded gitlink commit.
    UpToDate,
    /// Checked-out HEAD differs from the recorded gitlink commit.
    Moved,
    /// The gitlink has unmerged index stages.
    Conflict,
}

/// One submodule row in the superproject.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubmoduleEntry {
    /// Path relative to the superproject root (nested paths are joined with
    /// `/`).
    pub path: String,
    /// Submodule name from `.gitmodules`, or the path when absent.
    pub name: String,
    /// Configured URL with credentials stripped, when `.gitmodules` has one.
    pub url: Option<String>,
    /// Commit recorded in the superproject's gitlink.
    pub recorded: Oid,
    /// Checked-out HEAD of the submodule work tree, when initialized.
    pub checked_out: Option<Oid>,
    pub state: SubmoduleState,
    /// Submodule work tree has tracked modifications (untracked ignored).
    pub dirty: bool,
    /// True when the shared time budget ran out before this entry's work tree
    /// could be checked.
    pub not_checked: bool,
    /// Nesting depth: 1 for direct submodules.
    pub depth: u8,
}

/// One parsed gitlink entry from `git ls-files -s -z`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Gitlink {
    path: String,
    recorded: Oid,
    conflict: bool,
}

/// Read-only status of every submodule in `ctx`'s repository.
///
/// Top-level gitlinks are always listed; nested submodules are listed only
/// when their parent is initialized, up to [`MAX_SUBMODULE_DEPTH`] and
/// [`MAX_SUBMODULE_ENTRIES`]. Work stops probing when
/// [`SUBMODULE_STATUS_BUDGET`] is exhausted and remaining entries carry
/// `not_checked = true`.
pub fn submodule_status(ctx: &RepositoryContext) -> Result<Vec<SubmoduleEntry>, GitError> {
    submodule_status_with_budget(ctx, SUBMODULE_STATUS_BUDGET)
}

/// Like [`submodule_status`] with an explicit overall budget (used by tests
/// and callers that already hold a tighter deadline).
pub fn submodule_status_with_budget(
    ctx: &RepositoryContext,
    budget: Duration,
) -> Result<Vec<SubmoduleEntry>, GitError> {
    let deadline = Instant::now() + budget;
    let mut budget = Budget { deadline };
    let gitlinks = list_gitlinks(&ctx.root, &budget)?;
    let mut out = Vec::new();
    collect(
        gitlinks,
        &ctx.root,
        "",
        &ctx.git_dir,
        1,
        &mut budget,
        &mut out,
    );
    Ok(out)
}

struct Budget {
    deadline: Instant,
}

impl Budget {
    fn remaining(&self) -> Duration {
        self.deadline.saturating_duration_since(Instant::now())
    }

    fn expired(&self) -> bool {
        Instant::now() >= self.deadline
    }

    /// Per-command timeout, clamped to the remaining overall budget.
    fn command_timeout(&self) -> Duration {
        self.remaining().min(TIMEOUT_QUERY)
    }
}

#[allow(clippy::too_many_arguments)]
fn collect(
    gitlinks: Vec<Gitlink>,
    repo_dir: &Path,
    prefix: &str,
    git_dir: &Path,
    depth: u8,
    budget: &mut Budget,
    out: &mut Vec<SubmoduleEntry>,
) {
    let config = read_gitmodules(repo_dir, budget.command_timeout());
    for gitlink in gitlinks {
        if out.len() >= MAX_SUBMODULE_ENTRIES {
            break;
        }
        let full_path = repo_dir.join(&gitlink.path);
        let displayed_path = if prefix.is_empty() {
            gitlink.path.clone()
        } else {
            format!("{prefix}/{}", gitlink.path)
        };
        let configured = config.by_path.get(&gitlink.path);
        let rejected_name = configured
            .and_then(|meta| meta.name.as_deref())
            .is_some_and(|name| !safe_submodule_name(name));
        let meta = if rejected_name { None } else { configured };
        let name = meta
            .and_then(|meta| meta.name.clone())
            .unwrap_or_else(|| gitlink.path.clone());
        let url = meta
            .and_then(|meta| meta.url.as_deref())
            .map(sanitize_remote_urls)
            .filter(|url| !url.is_empty());
        let dot_git = full_path.join(".git");
        let module_dir = git_dir.join("modules").join(&name);

        let mut initialized = false;
        let mut checked_out = None;
        let mut dirty = false;
        let mut not_checked = false;
        if !gitlink.conflict && !rejected_name && fs::symlink_metadata(&dot_git).is_ok() {
            if budget.expired() {
                not_checked = true;
            } else {
                let timeout = budget.command_timeout();
                let mut dotted = FSMONITOR_OFF.to_vec();
                dotted.extend(["rev-parse", "--show-toplevel"]);
                match GitCommand::read(&full_path, dotted).timeout(timeout).run() {
                    Ok(out) if !out.truncated => {
                        let raw = String::from_utf8_lossy(&out.stdout);
                        let toplevel = raw.trim();
                        initialized =
                            !toplevel.is_empty() && same_path(Path::new(toplevel), &full_path);
                    }
                    Err(GitError::Timeout { .. }) => not_checked = true,
                    _ => {}
                }
            }
            if initialized {
                if !budget.expired() && !not_checked {
                    let timeout = budget.command_timeout();
                    let mut args = FSMONITOR_OFF.to_vec();
                    args.extend(["rev-parse", "--verify", "-q", "HEAD"]);
                    match GitCommand::read(&full_path, args).timeout(timeout).run() {
                        Ok(out) if !out.truncated => {
                            let raw = String::from_utf8_lossy(&out.stdout);
                            checked_out = Oid::new(raw.trim()).ok();
                        }
                        Ok(_) => {}
                        Err(GitError::Timeout { .. }) => not_checked = true,
                        Err(_) => not_checked = true,
                    }
                } else if budget.expired() && checked_out.is_none() {
                    not_checked = true;
                }
                if !not_checked && !budget.expired() {
                    let timeout = budget.command_timeout();
                    let mut args = FSMONITOR_OFF.to_vec();
                    args.extend([
                        "status",
                        "--porcelain=v2",
                        "--untracked-files=no",
                        "--ignore-submodules=all",
                        "-z",
                    ]);
                    match GitCommand::read(&full_path, args).timeout(timeout).run() {
                        Ok(out) => dirty = !out.stdout.is_empty(),
                        Err(GitError::Timeout { .. }) => not_checked = true,
                        Err(_) => not_checked = true,
                    }
                } else if budget.expired() && checked_out.is_none() {
                    not_checked = true;
                }
            }
        }

        let state = if gitlink.conflict {
            SubmoduleState::Conflict
        } else if !initialized || checked_out.is_none() {
            SubmoduleState::Uninitialized
        } else if checked_out.as_ref() != Some(&gitlink.recorded) {
            SubmoduleState::Moved
        } else {
            SubmoduleState::UpToDate
        };

        out.push(SubmoduleEntry {
            path: displayed_path.clone(),
            name,
            url,
            recorded: gitlink.recorded,
            checked_out,
            state,
            dirty,
            not_checked,
            depth,
        });

        if initialized
            && !not_checked
            && depth < MAX_SUBMODULE_DEPTH
            && out.len() < MAX_SUBMODULE_ENTRIES
            && !budget.expired()
        {
            let child_git_dir = submodule_git_dir(git_dir, &full_path, &out.last().unwrap().name)
                .unwrap_or_else(|| module_dir.clone());
            if let Ok(children) = list_gitlinks(&full_path, budget) {
                collect(
                    children,
                    &full_path,
                    &displayed_path,
                    &child_git_dir,
                    depth + 1,
                    budget,
                    out,
                );
            }
        }
    }
}

/// Resolve a submodule's git dir from the parent's modules directory or its
/// `.git` file/dir.
fn submodule_git_dir(parent_git_dir: &Path, full_path: &Path, name: &str) -> Option<PathBuf> {
    let module_dir = parent_git_dir.join("modules").join(name);
    if module_dir.exists() {
        return Some(module_dir);
    }
    let dot_git = full_path.join(".git");
    let meta = fs::symlink_metadata(&dot_git).ok()?;
    if meta.is_dir() {
        return Some(dot_git);
    }
    let text = fs::read_to_string(&dot_git).ok()?;
    let raw = text.trim().strip_prefix("gitdir:")?.trim();
    if raw.is_empty() {
        return None;
    }
    let path = PathBuf::from(raw);
    Some(if path.is_absolute() {
        path
    } else {
        full_path.join(path)
    })
}

/// Parse `git ls-files -s -z` output, keeping only mode `160000` gitlinks.
/// Unmerged stages mark the path conflicted; the recorded commit prefers
/// stage 2 (ours), then stage 3, stage 1, or stage 0.
fn parse_gitlinks(raw: &[u8]) -> Result<Vec<Gitlink>, GitError> {
    struct Acc {
        path: String,
        stages: [Option<Oid>; 4],
        conflict: bool,
    }
    let mut order: Vec<String> = Vec::new();
    let mut accs: HashMap<String, Acc> = HashMap::new();
    for record in raw.split(|byte| *byte == 0) {
        if record.is_empty() {
            continue;
        }
        let Some(tab) = record.iter().position(|byte| *byte == b'\t') else {
            continue;
        };
        let meta = &record[..tab];
        let path_bytes = &record[tab + 1..];
        let mut fields = meta.split(|byte| *byte == b' ');
        let (Some(mode), Some(oid), Some(stage)) = (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        if mode != b"160000" {
            continue;
        }
        let Some(stage) = std::str::from_utf8(stage)
            .ok()
            .and_then(|s| s.parse::<usize>().ok())
            .filter(|stage| *stage <= 3)
        else {
            continue;
        };
        let oid = Oid::new(std::str::from_utf8(oid).unwrap_or_default())?;
        let path = String::from_utf8_lossy(path_bytes).into_owned();
        let acc = accs.entry(path.clone()).or_insert_with(|| {
            order.push(path.clone());
            Acc {
                path,
                stages: [None, None, None, None],
                conflict: false,
            }
        });
        if stage == 0 {
            if acc.stages[0].is_none() {
                acc.stages[0] = Some(oid);
            }
        } else {
            acc.conflict = true;
            if acc.stages[stage].is_none() {
                acc.stages[stage] = Some(oid);
            }
        }
    }
    let mut links = Vec::with_capacity(order.len());
    for path in order {
        let Some(acc) = accs.remove(&path) else {
            continue;
        };
        let recorded = acc.stages[2]
            .clone()
            .or_else(|| acc.stages[3].clone())
            .or_else(|| acc.stages[1].clone())
            .or_else(|| acc.stages[0].clone());
        let Some(recorded) = recorded else {
            continue;
        };
        links.push(Gitlink {
            path: acc.path,
            recorded,
            conflict: acc.conflict,
        });
    }
    Ok(links)
}

const FSMONITOR_OFF: [&str; 2] = ["-c", "core.fsmonitor=false"];

/// Whether `a` and `b` name the same directory, resolving symlinks when both
/// exist.
fn same_path(a: &Path, b: &Path) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

/// Git rejects submodule names that are absolute or contain `..` components.
fn safe_submodule_name(name: &str) -> bool {
    !name.is_empty()
        && !Path::new(name).is_absolute()
        && !name.split(['/', '\\']).any(|part| part == "..")
}

fn list_gitlinks(root: &Path, budget: &Budget) -> Result<Vec<Gitlink>, GitError> {
    if budget.expired() {
        return Err(GitError::Timeout {
            args: "ls-files -s -z".to_string(),
            after: Duration::ZERO,
        });
    }
    let mut args = FSMONITOR_OFF.to_vec();
    args.extend(["ls-files", "-s", "-z"]);
    let out = GitCommand::read(root, args)
        .timeout(budget.command_timeout())
        .run()?;
    if out.truncated {
        return Err(GitError::Parse {
            what: "submodule",
            detail: "ls-files output truncated".to_string(),
        });
    }
    parse_gitlinks(&out.stdout)
}

#[derive(Debug, Default)]
struct SubmoduleMeta {
    name: Option<String>,
    url: Option<String>,
}

#[derive(Debug, Default)]
struct GitmodulesConfig {
    by_path: HashMap<String, SubmoduleMeta>,
}

/// Read `.gitmodules` in `repo_dir`. Missing file or unreadable config yields
/// an empty map, so callers fall back to names from paths.
fn read_gitmodules(repo_dir: &Path, timeout: Duration) -> GitmodulesConfig {
    let file = repo_dir.join(".gitmodules");
    if !file.is_file() || timeout.is_zero() {
        return GitmodulesConfig::default();
    }
    let file_text = file.to_string_lossy().into_owned();
    let mut args = FSMONITOR_OFF.to_vec();
    args.extend([
        "config",
        "-f",
        file_text.as_str(),
        "-z",
        "--get-regexp",
        r"^submodule\..*\.(path|url)$",
    ]);
    let out = match GitCommand::read(repo_dir, args).timeout(timeout).run() {
        Ok(out) if !out.truncated => out,
        _ => return GitmodulesConfig::default(),
    };
    let mut by_name: HashMap<String, (Option<String>, Option<String>)> = HashMap::new();
    for record in out.stdout.split(|byte| *byte == 0) {
        if record.is_empty() {
            continue;
        }
        let Some(nl) = record.iter().position(|byte| *byte == b'\n') else {
            continue;
        };
        let key = String::from_utf8_lossy(&record[..nl]);
        let value = String::from_utf8_lossy(&record[nl + 1..]).into_owned();
        let Some((name, field)) = key
            .strip_prefix("submodule.")
            .and_then(|rest| rest.rsplit_once('.'))
        else {
            continue;
        };
        let entry = by_name.entry(name.to_string()).or_default();
        match field {
            "path" => entry.0 = Some(value),
            "url" => entry.1 = Some(value),
            _ => {}
        }
    }
    let mut config = GitmodulesConfig::default();
    for (name, (path, url)) in by_name {
        let Some(path) = path else { continue };
        config.by_path.insert(
            path,
            SubmoduleMeta {
                name: Some(name),
                url,
            },
        );
    }
    config
}
