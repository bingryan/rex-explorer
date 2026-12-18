//! Git official plugin.
//!
//! V3 (spec §8.1/§9):
//! * facts (`get_facts`): `git.status_line` (branch, dirty, ahead/behind,
//!   last commit) plus `git.repo_status` (structured per-repository records the
//!   CLI folds into `repositories`).
//! * sections (`get_sections`): `git.repositories`, one line per repository.
//! * actions (`command.execute`): `git.action.status`, `git.action.fetch`,
//!   unchanged from V2.
//!
//! Repositories probed are the project root itself when it is a Git work tree,
//! otherwise its immediate child directories that contain a `.git` entry
//! (bounded and sorted, so output is deterministic).
//!
//! External binary override: `REX_EXPLORER_GIT_BIN` (default `git`).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use serde_json::{Value, json};

use crate::{
    CommandResult, args_root_path, bin_from_env, bounded_tail, context_root_path, context_str,
    run_bounded,
};

pub const GIT_BIN_ENV: &str = "REX_EXPLORER_GIT_BIN";

/// Fact id carrying structured repository records for `list --facts`.
///
/// Each of its `detail_parts` is a JSON object
/// `{"name","branch","dirty","ahead","behind"}` (`ahead`/`behind` null when
/// unknown). The CLI replaces `repositories` entries from this fact and drops
/// it from the merged `facts` fragments (see `docs/cli-json.md`).
pub const REPOSITORIES_FACT_ID: &str = "git.repo_status";

/// Fact + section priority for the git contribution (spec §9: status sample
/// lists git above tasks). Ascending order, so 20 renders first.
pub const CONTRIBUTION_PRIORITY: i64 = 20;

/// Upper bound on child directories probed when the project root is not
/// itself a Git work tree; keeps a pathological tree from stalling `status`.
pub const MAX_CHILD_REPOS: usize = 8;

static ROOT_CACHE: LazyLock<Mutex<HashMap<String, String>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Declared contributions: palette actions only. Facts/sections live in the
/// manifest (`[plugin.contributions]`) and are served via `get_facts` /
/// `get_sections`, not through `ui.get_contributions` (V3 §8.2/§8.3).
pub fn contributions() -> Value {
    json!([
        {
            "type": "action",
            "id": "git.action.status",
            "title": "Git: Status",
            "placement": { "page": "project.detail" },
            "priority": 30
        },
        {
            "type": "action",
            "id": "git.action.fetch",
            "title": "Git: Fetch",
            "placement": { "page": "project.detail" },
            "priority": 31
        }
    ])
}

enum RepoProbe {
    NotRepo,
    Error(String),
    Repo,
}

fn git_bin() -> String {
    bin_from_env(GIT_BIN_ENV, "git")
}

const GIT_SHORT_TIMEOUT: Duration = Duration::from_secs(2);
const GIT_FETCH_TIMEOUT: Duration = Duration::from_secs(8);

/// Environment that keeps git from prompting or launching credential UIs.
const GIT_NON_INTERACTIVE: &[(&str, &str)] =
    &[("GIT_TERMINAL_PROMPT", "0"), ("GCM_INTERACTIVE", "never")];

fn git_run(
    bin: &str,
    root: &str,
    args: &[&str],
    timeout: Duration,
) -> std::io::Result<CommandResult> {
    let mut full_args: Vec<String> = vec!["-C".to_string(), root.to_string()];
    full_args.extend(args.iter().map(|arg| arg.to_string()));
    run_bounded(bin, &full_args, None, GIT_NON_INTERACTIVE, timeout, true)
}

fn git_output(bin: &str, root: &str, args: &[&str]) -> std::io::Result<CommandResult> {
    git_run(bin, root, args, GIT_SHORT_TIMEOUT)
}

fn git_stdout(bin: &str, root: &str, args: &[&str]) -> Option<String> {
    match git_output(bin, root, args) {
        Ok(output) if output.success() => Some(output.stdout.trim().to_string()),
        _ => None,
    }
}

fn probe_repo(bin: &str, root: &str) -> RepoProbe {
    match git_output(bin, root, &["rev-parse", "--is-inside-work-tree"]) {
        Ok(output) if output.success() => {
            if output.stdout.trim() == "true" {
                RepoProbe::Repo
            } else {
                RepoProbe::NotRepo
            }
        }
        Ok(output) if output.timed_out => RepoProbe::Error("git timed out".to_string()),
        Ok(_) => RepoProbe::NotRepo,
        Err(error) => RepoProbe::Error(format!("git unavailable: {error}")),
    }
}

fn current_branch(bin: &str, root: &str) -> String {
    if let Some(name) = git_stdout(bin, root, &["rev-parse", "--abbrev-ref", "HEAD"]) {
        if !name.is_empty() && name != "HEAD" {
            return name;
        }
        if let Some(sha) = git_stdout(bin, root, &["rev-parse", "--short", "HEAD"])
            && !sha.is_empty()
        {
            return format!("{sha} (detached)");
        }
        return "(detached)".to_string();
    }
    // Unborn branch (empty repository) has no commits but a symbolic HEAD.
    if let Some(name) = git_stdout(bin, root, &["symbolic-ref", "--short", "HEAD"])
        && !name.is_empty()
    {
        return name;
    }
    "(detached)".to_string()
}

fn status_counts(bin: &str, root: &str) -> (u64, u64, u64) {
    let text = match git_output(bin, root, &["status", "--porcelain"]) {
        Ok(output) if output.success() => output.stdout,
        _ => return (0, 0, 0),
    };
    let mut staged = 0;
    let mut unstaged = 0;
    let mut untracked = 0;
    for line in text.lines() {
        if line.is_empty() {
            continue;
        }
        if line.starts_with("??") {
            untracked += 1;
            continue;
        }
        let bytes = line.as_bytes();
        if bytes
            .first()
            .is_some_and(|byte| *byte != b' ' && *byte != b'!')
        {
            staged += 1;
        }
        if bytes.get(1).is_some_and(|byte| *byte != b' ') {
            unstaged += 1;
        }
    }
    (staged, unstaged, untracked)
}

/// `(ahead, behind)` versus the upstream branch; `(None, None)` when the repo
/// has no upstream (or git fails), never an error.
fn ahead_behind(bin: &str, root: &str) -> (Option<u64>, Option<u64>) {
    let Some(text) = git_stdout(
        bin,
        root,
        &["rev-list", "--left-right", "--count", "@{upstream}...HEAD"],
    ) else {
        return (None, None);
    };
    let mut parts = text.split_whitespace();
    let behind = parts.next().and_then(|value| value.parse::<u64>().ok());
    let ahead = parts.next().and_then(|value| value.parse::<u64>().ok());
    (ahead, behind)
}

/// Latest commit as `"<short-sha> <subject>"`; `None` for an unborn branch.
fn last_commit(bin: &str, root: &str) -> Option<String> {
    let line = git_stdout(bin, root, &["log", "-n", "1", "--oneline"])?;
    let line = line.trim();
    if line.is_empty() {
        None
    } else {
        Some(bounded_tail(line))
    }
}

/// One probed repository, as needed by facts and sections.
#[derive(Debug, Clone)]
struct RepoInfo {
    name: String,
    branch: String,
    dirty: u64,
    ahead: Option<u64>,
    behind: Option<u64>,
    commit: Option<String>,
}

fn repo_name(root: &str) -> String {
    Path::new(root)
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| root.to_string())
}

fn repo_info(bin: &str, root: &str) -> RepoInfo {
    let (staged, unstaged, untracked) = status_counts(bin, root);
    let (ahead, behind) = ahead_behind(bin, root);
    RepoInfo {
        name: repo_name(root),
        branch: current_branch(bin, root),
        dirty: staged + unstaged + untracked,
        ahead,
        behind,
        commit: last_commit(bin, root),
    }
}

/// Repository roots for one project context.
///
/// * The project root itself when it is a Git work tree.
/// * Otherwise the immediate child directories that contain a `.git` entry,
///   sorted by name and capped at [`MAX_CHILD_REPOS`].
///
/// A probe error (e.g. git timing out) yields no targets: a stall must never
/// turn into a partial or misleading contribution.
fn repo_roots(bin: &str, root: &str) -> Vec<String> {
    let path = Path::new(root);
    if !path.is_dir() {
        return Vec::new();
    }
    match probe_repo(bin, root) {
        RepoProbe::Repo => vec![root.to_string()],
        RepoProbe::Error(_) => Vec::new(),
        RepoProbe::NotRepo => {
            let Ok(entries) = std::fs::read_dir(path) else {
                return Vec::new();
            };
            let mut candidates: Vec<PathBuf> = entries
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .filter(|child| child.is_dir() && child.join(".git").exists())
                .collect();
            candidates.sort();
            candidates
                .into_iter()
                .take(MAX_CHILD_REPOS)
                .map(|child| child.to_string_lossy().to_string())
                .collect()
        }
    }
}

fn probe_repos(root: &str) -> Vec<RepoInfo> {
    let bin = git_bin();
    repo_roots(&bin, root)
        .iter()
        .map(|repo| repo_info(&bin, repo))
        .collect()
}

/// `{ "facts": [ { id, subtitle_parts, detail_parts, priority } ] }`.
///
/// Two fact kinds (task 2.2 design decision):
/// * `git.status_line` — picker-row fragments: the primary repository's branch
///   first, then changed/ahead/behind markers summed across the project's
///   repositories, with the repository count and last commit in the details.
/// * [`REPOSITORIES_FACT_ID`] — one JSON object per detail part (name, branch,
///   dirty, ahead, behind). The CLI parses it to fill the `repositories` array
///   of `list --facts` and excludes it from the merged row fragments; the
///   encoding is documented in `docs/cli-json.md`.
///
/// No repositories (or a stalled git) yields an empty fact list.
pub fn facts(params: &Value) -> Value {
    let Some(root) = context_root_path(params) else {
        return json!({ "facts": [] });
    };
    let repos = probe_repos(&root);
    let Some(primary) = repos.first() else {
        return json!({ "facts": [] });
    };

    let dirty: u64 = repos.iter().map(|repo| repo.dirty).sum();
    let ahead: u64 = repos.iter().filter_map(|repo| repo.ahead).sum();
    let behind: u64 = repos.iter().filter_map(|repo| repo.behind).sum();

    let mut subtitle_parts = vec![primary.branch.clone()];
    subtitle_parts.push(if dirty == 0 {
        "clean".to_string()
    } else {
        format!("{dirty} modified")
    });
    if ahead > 0 {
        subtitle_parts.push(format!("{ahead} ahead"));
    }
    if behind > 0 {
        subtitle_parts.push(format!("{behind} behind"));
    }

    let mut detail_parts = vec![format!(
        "{} repo{}",
        repos.len(),
        if repos.len() == 1 { "" } else { "s" }
    )];
    if let Some(commit) = &primary.commit {
        detail_parts.push(format!("last commit {commit}"));
    }

    let repository_parts: Vec<String> = repos
        .iter()
        .map(|repo| {
            json!({
                "name": repo.name,
                "branch": repo.branch,
                "dirty": repo.dirty,
                "ahead": repo.ahead,
                "behind": repo.behind,
            })
            .to_string()
        })
        .collect();

    json!({
        "facts": [
            {
                "id": "git.status_line",
                "subtitle_parts": subtitle_parts,
                "detail_parts": detail_parts,
                "priority": CONTRIBUTION_PRIORITY
            },
            {
                "id": REPOSITORIES_FACT_ID,
                "subtitle_parts": [],
                "detail_parts": repository_parts,
                "priority": CONTRIBUTION_PRIORITY + 1
            }
        ]
    })
}

/// One `label value [status]` line per repository.
fn section_line(repo: &RepoInfo) -> Value {
    let mut parts = vec![repo.branch.clone()];
    parts.push(if repo.dirty == 0 {
        "clean".to_string()
    } else {
        format!("{} modified", repo.dirty)
    });
    if let Some(ahead) = repo.ahead.filter(|count| *count > 0) {
        parts.push(format!("{ahead} ahead"));
    }
    if let Some(behind) = repo.behind.filter(|count| *count > 0) {
        parts.push(format!("{behind} behind"));
    }
    json!({
        "label": repo.name,
        "value": parts.join(" · "),
        "status": if repo.dirty == 0 { "ok" } else { "warning" }
    })
}

/// `{ "sections": [ { id, title, priority, lines } ] }` for the status pane.
/// Empty (no repositories, stalled git, missing context) means the host omits
/// the section entirely.
pub fn sections(params: &Value) -> Value {
    let Some(root) = context_root_path(params) else {
        return json!({ "sections": [] });
    };
    let repos = probe_repos(&root);
    if repos.is_empty() {
        return json!({ "sections": [] });
    }
    let lines: Vec<Value> = repos.iter().map(section_line).collect();
    json!({
        "sections": [{
            "id": "git.repositories",
            "title": "Git",
            "priority": CONTRIBUTION_PRIORITY,
            "lines": lines
        }]
    })
}

fn execute_project_id(params: &Value) -> Option<String> {
    let from_args = params
        .get("args")
        .and_then(|args| args.get("project_id"))
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    from_args
        .or_else(|| context_str(params, "project_id"))
        .filter(|value| !value.is_empty())
}

fn resolve_execute_root(params: &Value) -> Option<String> {
    if let Some(root) = args_root_path(params) {
        if let Some(project_id) = execute_project_id(params)
            && let Ok(mut cache) = ROOT_CACHE.lock()
        {
            cache.insert(project_id, root.clone());
        }
        return Some(root);
    }
    // Host Wave A passes args.root_path; if a caller only provides project_id,
    // fall back to the root observed during the last fact/section collection.
    let project_id = execute_project_id(params)?;
    ROOT_CACHE.lock().ok()?.get(&project_id).cloned()
}

fn status_message(params: &Value) -> Value {
    let Some(root) = resolve_execute_root(params) else {
        return json!({ "message": "missing project root" });
    };
    let path = Path::new(&root);
    if !path.exists() {
        return json!({ "message": format!("project root not found: {root}") });
    }
    if !path.is_dir() {
        return json!({ "message": format!("project root is not a directory: {root}") });
    }
    let bin = git_bin();
    match probe_repo(&bin, &root) {
        RepoProbe::NotRepo => json!({ "message": "Not a Git repository" }),
        RepoProbe::Error(message) => json!({ "message": message }),
        RepoProbe::Repo => {
            let branch = current_branch(&bin, &root);
            let (staged, unstaged, untracked) = status_counts(&bin, &root);
            let message = if staged == 0 && unstaged == 0 && untracked == 0 {
                format!("branch {branch}: clean")
            } else {
                format!(
                    "branch {branch}: {staged} staged, {unstaged} unstaged, {untracked} untracked"
                )
            };
            json!({ "message": message })
        }
    }
}

fn fetch_message(params: &Value) -> Value {
    let Some(root) = resolve_execute_root(params) else {
        return json!({ "message": "missing project root" });
    };
    let path = Path::new(&root);
    if !path.exists() {
        return json!({ "message": format!("project root not found: {root}") });
    }
    if !path.is_dir() {
        return json!({ "message": format!("project root is not a directory: {root}") });
    }
    let bin = git_bin();
    match git_run(
        &bin,
        &root,
        &["fetch", "--all", "--prune"],
        GIT_FETCH_TIMEOUT,
    ) {
        Err(error) => json!({ "message": format!("git unavailable: {error}") }),
        Ok(output) if output.success() => json!({ "message": "fetch complete" }),
        Ok(output) => {
            if output.timed_out {
                return json!({ "message": "fetch timed out" });
            }
            let code = output.code();
            let mut tail = bounded_tail(&output.stderr);
            if tail.is_empty() {
                tail = bounded_tail(&output.stdout);
            }
            let message = if tail.is_empty() {
                format!("fetch failed (exit {code})")
            } else {
                format!("fetch failed (exit {code}): {tail}")
            };
            json!({ "message": message })
        }
    }
}

pub fn execute(command_id: &str, params: &Value) -> Result<Value, (i64, String)> {
    match command_id {
        "git.action.status" => Ok(status_message(params)),
        "git.action.fetch" => Ok(fetch_message(params)),
        _ => Err((-32602, format!("unknown command: {command_id}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repo_roots_ignore_missing_directory() {
        assert!(repo_roots("git", "/definitely/not/here").is_empty());
    }
}
