//! Remote sync operations: fetch, pull, and push.
//!
//! Every command runs through the bounded executor with a network timeout
//! ([`TIMEOUT_NETWORK`] by default), argument arrays only, and no interactive
//! prompts. Pull is fast-forward only by default; a diverged fast-forward
//! reports [`GitError::Diverged`] so callers can offer rebase or merge as an
//! explicit choice. Push never forces and refuses to guess between multiple
//! remotes.

use std::path::PathBuf;
use std::process::Stdio;
use std::sync::LazyLock;
use std::time::Duration;

use super::error::GitError;
use super::exec::{CancelToken, GIT_BIN_ENV, GitCommand, TIMEOUT_NETWORK, TIMEOUT_PROBE};
use super::in_progress::{self, InProgressKind};
use super::repo::{Head, RepositoryContext, common_dir};

/// Options shared by the network commands.
#[derive(Debug, Clone)]
pub struct SyncOptions {
    /// Hard deadline for one network command. Defaults to 120 s.
    pub timeout: Duration,
    /// Cooperative cancellation for an in-flight network command.
    pub cancel: Option<CancelToken>,
}

impl Default for SyncOptions {
    fn default() -> Self {
        Self {
            timeout: TIMEOUT_NETWORK,
            cancel: None,
        }
    }
}

impl SyncOptions {
    pub fn with_timeout(timeout: Duration) -> Self {
        Self {
            timeout,
            cancel: None,
        }
    }

    pub fn with_cancel(mut self, cancel: CancelToken) -> Self {
        self.cancel = Some(cancel);
        self
    }
}

/// Pull integration strategy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PullStrategy {
    /// `pull --no-rebase --ff-only` (the default).
    FastForward,
    /// `pull --rebase`.
    Rebase,
    /// `pull --no-rebase --ff`.
    Merge,
}

impl PullStrategy {
    pub fn label(self) -> &'static str {
        match self {
            PullStrategy::FastForward => "fast-forward",
            PullStrategy::Rebase => "rebase",
            PullStrategy::Merge => "merge",
        }
    }
}

/// How a successful pull moved HEAD.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PullOutcome {
    UpToDate,
    FastForward,
    Rebase,
    Merge,
    /// The pull completed, but applying its autostash left unmerged paths.
    AutostashConflicts,
}

/// The remote, pushed branch, and destination branch a successful push
/// updated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PushResult {
    pub remote: String,
    pub branch: String,
    pub destination: String,
    pub set_upstream: bool,
}

fn failed(message: impl Into<String>) -> GitError {
    GitError::Failed {
        code: None,
        stderr: message.into(),
    }
}

fn validate_remote(remote: &str) -> Result<(), GitError> {
    if remote.is_empty()
        || remote.starts_with('-')
        || remote
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return Err(failed(format!("invalid remote name: {remote:?}")));
    }
    Ok(())
}

fn validate_branch(branch: &str) -> Result<(), GitError> {
    if branch.is_empty()
        || branch.starts_with('-')
        || branch.starts_with('+')
        || branch
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return Err(failed(format!("invalid branch name: {branch:?}")));
    }
    Ok(())
}

fn validate_merge_source(source: &str) -> Result<(), GitError> {
    if source.is_empty()
        || source.starts_with('-')
        || source
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return Err(failed(format!("invalid upstream merge source: {source:?}")));
    }
    Ok(())
}

/// Whether `git pull -h` advertises the negatable `--all` flag (added with
/// `--no-all` in 2.44).
fn pull_help_supports_no_all(help: &str) -> bool {
    help.contains("--no-all") || help.contains("--[no-]all")
}

/// Whether the installed Git supports `pull --no-all` (added in 2.44).
fn git_supports_pull_no_all() -> bool {
    static SUPPORT: LazyLock<bool> = LazyLock::new(|| {
        let bin = std::env::var(GIT_BIN_ENV)
            .ok()
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "git".to_string());
        let Ok(output) = std::process::Command::new(bin)
            .args(["pull", "-h"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
        else {
            return false;
        };
        let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
        text.push_str(&String::from_utf8_lossy(&output.stderr));
        pull_help_supports_no_all(&text)
    });
    *SUPPORT
}

fn run_network(
    ctx: &RepositoryContext,
    args: Vec<String>,
    opts: &SyncOptions,
) -> Result<(), GitError> {
    let mut command = GitCommand::write(&ctx.root, args)
        .timeout(opts.timeout)
        .network(true);
    if let Some(cancel) = opts.cancel.clone() {
        command = command.cancel_token(cancel);
    }
    command.run().map(|_| ())
}

/// Read one config key from any Git config scope. Probe failures are
/// reported as `GitError::Failed`; a missing key is `None`.
fn config_value(ctx: &RepositoryContext, key: &str) -> Result<Option<String>, GitError> {
    let (code, out, stderr) = GitCommand::read(&ctx.root, ["config", "--get", key])
        .timeout(TIMEOUT_PROBE)
        .run_unchecked()?;
    match code {
        Some(0) => {
            if out.truncated {
                return Err(GitError::Parse {
                    what: "git config",
                    detail: format!("{key} output truncated"),
                });
            }
            let value = String::from_utf8_lossy(&out.stdout).trim().to_string();
            Ok((!value.is_empty()).then_some(value))
        }
        Some(1) => Ok(None),
        _ => Err(GitError::Failed { code, stderr }),
    }
}

/// Read one boolean config key (`git config --bool --get`).
pub(crate) fn config_bool(ctx: &RepositoryContext, key: &str) -> Option<bool> {
    let (code, out, _) = GitCommand::read(&ctx.root, ["config", "--bool", "--get", key])
        .timeout(TIMEOUT_PROBE)
        .run_unchecked()
        .ok()?;
    if code != Some(0) || out.truncated {
        return None;
    }
    match String::from_utf8_lossy(&out.stdout)
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "true" | "yes" | "on" | "1" => Some(true),
        "false" | "no" | "off" | "0" => Some(false),
        _ => None,
    }
}

/// Resolve `branch.<branch>.rebase` first, then `pull.rebase`.
fn pull_rebase_value(ctx: &RepositoryContext, branch: Option<&str>) -> Option<String> {
    if let Some(branch) = branch
        && let Ok(Some(value)) = branch_config_value(ctx, branch, "rebase")
    {
        return Some(value);
    }
    config_value(ctx, "pull.rebase").ok().flatten()
}

/// The user's `pull.rebase` preference, used only to pre-select a choice in
/// the diverged-pull picker. `branch.<name>.rebase` wins over `pull.rebase`.
pub fn preferred_pull_strategy(ctx: &RepositoryContext) -> PullStrategy {
    let branch = match &ctx.head {
        Head::Branch(branch) | Head::Unborn(branch) => Some(branch.as_str()),
        Head::Detached(_) => None,
    };
    let Some(value) = pull_rebase_value(ctx, branch) else {
        return PullStrategy::Rebase;
    };
    if matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "false" | "no" | "off" | "0"
    ) {
        PullStrategy::Merge
    } else {
        PullStrategy::Rebase
    }
}

/// The configured remotes, sorted for deterministic pickers.
pub fn remotes(ctx: &RepositoryContext) -> Result<Vec<String>, GitError> {
    let out = GitCommand::read(&ctx.root, ["remote"])
        .timeout(TIMEOUT_PROBE)
        .run()?;
    if out.truncated {
        return Err(GitError::Parse {
            what: "remotes",
            detail: "git remote output truncated".to_string(),
        });
    }
    let mut remotes: Vec<String> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect();
    remotes.sort();
    remotes.dedup();
    Ok(remotes)
}

/// Read one local `branch.<name>.<key>` config value.
fn branch_config_value(
    ctx: &RepositoryContext,
    branch: &str,
    key: &str,
) -> Result<Option<String>, GitError> {
    let full = format!("branch.{branch}.{key}");
    let (code, out, stderr) =
        GitCommand::read(&ctx.root, ["config", "--local", "--get", full.as_str()])
            .timeout(TIMEOUT_PROBE)
            .run_unchecked()?;
    match code {
        Some(0) => {
            if out.truncated {
                return Err(GitError::Parse {
                    what: "branch config",
                    detail: format!("{full} output truncated"),
                });
            }
            let value = String::from_utf8_lossy(&out.stdout).trim().to_string();
            Ok((!value.is_empty()).then_some(value))
        }
        Some(1) => Ok(None),
        _ => Err(GitError::Failed { code, stderr }),
    }
}

/// The remote for the current branch (or the sole configured remote), if it
/// can be resolved without asking the user.
pub fn branch_remote(ctx: &RepositoryContext) -> Result<Option<String>, GitError> {
    let configured = match &ctx.head {
        Head::Branch(branch) | Head::Unborn(branch) => branch_config_value(ctx, branch, "remote")?,
        Head::Detached(_) => None,
    };
    if let Some(remote) = configured {
        if remote == "." {
            return Ok(None);
        }
        return Ok(Some(remote));
    }
    let list = remotes(ctx)?;
    if list.len() == 1 {
        Ok(Some(list[0].clone()))
    } else {
        Ok(None)
    }
}

fn branch_name<'a>(ctx: &'a RepositoryContext, action: &str) -> Result<&'a str, GitError> {
    match &ctx.head {
        Head::Branch(branch) => {
            validate_branch(branch)?;
            Ok(branch.as_str())
        }
        Head::Detached(_) => Err(failed(format!(
            "cannot {action}: detached HEAD — check out a branch first"
        ))),
        Head::Unborn(branch) => Err(failed(format!(
            "cannot {action}: branch {branch} has no commits yet"
        ))),
    }
}

fn head_oid(ctx: &RepositoryContext) -> Option<String> {
    let out = GitCommand::read(&ctx.root, ["rev-parse", "--verify", "--quiet", "HEAD"])
        .timeout(TIMEOUT_PROBE)
        .run()
        .ok()?;
    if out.truncated {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!text.is_empty()).then_some(text)
}

/// `(ahead, behind)` of HEAD relative to `@{upstream}`.
fn ahead_behind_upstream(ctx: &RepositoryContext) -> Option<(u32, u32)> {
    let out = GitCommand::read(
        &ctx.root,
        ["rev-list", "--left-right", "--count", "@{upstream}...HEAD"],
    )
    .timeout(TIMEOUT_PROBE)
    .run()
    .ok()?;
    if out.truncated {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut parts = text.split_whitespace();
    let behind = parts.next()?.parse::<u32>().ok()?;
    let ahead = parts.next()?.parse::<u32>().ok()?;
    Some((ahead, behind))
}

/// Fetch one remote with pruning (`fetch --prune <remote>`), or every remote
/// with `None` (`fetch --prune --all`).
pub fn fetch(ctx: &RepositoryContext, remote: Option<&str>) -> Result<(), GitError> {
    fetch_with(ctx, remote, &SyncOptions::default())
}

/// Read every `remote.<name>.fetch` refspec. Probe failures fail closed so a
/// remote with an unreadable refspec configuration cannot bypass the local
/// branch guard. A missing key (exit 1) is an empty refspec list.
fn remote_fetch_refspecs(ctx: &RepositoryContext, remote: &str) -> Result<Vec<String>, GitError> {
    let key = format!("remote.{remote}.fetch");
    let probe_failed = |detail: String| {
        failed(format!(
            "refusing to fetch {remote}: could not read {key}: {detail} — use a terminal"
        ))
    };
    let (code, out, stderr) = GitCommand::read(&ctx.root, ["config", "--get-all", key.as_str()])
        .timeout(TIMEOUT_PROBE)
        .run_unchecked()
        .map_err(|err| probe_failed(err.to_string()))?;
    match code {
        Some(0) => {
            if out.truncated {
                return Err(probe_failed("output truncated".to_string()));
            }
            Ok(String::from_utf8_lossy(&out.stdout)
                .lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .map(str::to_string)
                .collect())
        }
        Some(1) => Ok(Vec::new()),
        other => {
            let detail = stderr.trim();
            Err(probe_failed(if detail.is_empty() {
                format!("git exited with {other:?}")
            } else {
                detail.to_string()
            }))
        }
    }
}

/// Path of a legacy `.git/remotes/<remote>` or `.git/branches/<remote>`
/// definition, whose fetch refspecs are invisible to `remote.<name>.fetch`.
fn legacy_remote_definition(ctx: &RepositoryContext, remote: &str) -> Option<PathBuf> {
    let common = common_dir(&ctx.git_dir);
    [
        common.join("remotes").join(remote),
        common.join("branches").join(remote),
    ]
    .into_iter()
    .find(|path| path.exists())
}

/// Whether a fetch refspec writes anywhere outside `refs/remotes/`.
fn refspec_writes_local_refs(refspec: &str) -> bool {
    let refspec = refspec.trim();
    if refspec.starts_with('^') {
        return false;
    }
    let Some((_, destination)) = refspec.split_once(':') else {
        return false;
    };
    let destination = destination.trim();
    !destination.is_empty() && !destination.starts_with("refs/remotes/")
}

/// Refuse a fetch whose configured refspecs write outside `refs/remotes/`:
/// pruning or forced updates would otherwise rewrite or delete local branches.
fn refuse_local_branch_fetches(
    ctx: &RepositoryContext,
    remotes: &[String],
) -> Result<(), GitError> {
    for remote in remotes {
        if let Some(path) = legacy_remote_definition(ctx, remote) {
            return Err(failed(format!(
                "refusing to fetch {remote}: legacy remote definition {} exists — use a terminal",
                path.display()
            )));
        }
        for refspec in remote_fetch_refspecs(ctx, remote)? {
            if refspec_writes_local_refs(&refspec) {
                return Err(failed(format!(
                    "refusing to fetch {remote}: remote.{remote}.fetch refspec {refspec:?} writes outside refs/remotes/ — this remote writes local branches; fetch it in a terminal"
                )));
            }
        }
    }
    Ok(())
}

pub fn fetch_with(
    ctx: &RepositoryContext,
    remote: Option<&str>,
    opts: &SyncOptions,
) -> Result<(), GitError> {
    let selected = match remote {
        Some(remote) => {
            validate_remote(remote)?;
            vec![remote.to_string()]
        }
        None => remotes(ctx)?,
    };
    refuse_local_branch_fetches(ctx, &selected)?;
    let mut args = vec![
        "fetch".to_string(),
        "--prune".to_string(),
        "--no-prune-tags".to_string(),
    ];
    match remote {
        Some(remote) => args.push(remote.to_string()),
        None => args.push("--all".to_string()),
    }
    run_network(ctx, args, opts)
}

/// Fetch every remote with pruning.
pub fn fetch_all(ctx: &RepositoryContext) -> Result<(), GitError> {
    fetch(ctx, None)
}

/// Pull the current branch with the given integration strategy.
pub fn pull(ctx: &RepositoryContext, strategy: PullStrategy) -> Result<PullOutcome, GitError> {
    pull_with(ctx, strategy, &SyncOptions::default())
}

pub fn pull_with(
    ctx: &RepositoryContext,
    strategy: PullStrategy,
    opts: &SyncOptions,
) -> Result<PullOutcome, GitError> {
    let branch = branch_name(ctx, "pull")?.to_string();
    in_progress::refuse_in_progress(ctx, "pull")?;
    let merge = match branch_config_value(ctx, &branch, "merge")? {
        Some(merge) => merge,
        None => return Err(GitError::NoUpstream { branch }),
    };
    validate_merge_source(&merge)?;
    let pull_remote = match branch_config_value(ctx, &branch, "remote")? {
        Some(remote) => remote,
        None => "origin".to_string(),
    };
    validate_remote(&pull_remote)?;
    if pull_remote != "." {
        refuse_local_branch_fetches(ctx, std::slice::from_ref(&pull_remote))?;
        if config_bool(ctx, "fetch.pruneTags") == Some(true)
            || config_bool(ctx, &format!("remote.{pull_remote}.pruneTags")) == Some(true)
        {
            return Err(failed(format!(
                "refusing to pull {branch}: fetch.pruneTags or remote.{pull_remote}.pruneTags is enabled and pull would prune local-only tags — disable pruneTags or pull in a terminal"
            )));
        }
    }
    let before = head_oid(ctx);
    let mut args = vec!["pull".to_string()];
    if git_supports_pull_no_all() {
        args.push("--no-all".to_string());
    }
    match strategy {
        PullStrategy::FastForward => {
            args.push("--no-rebase".to_string());
            args.push("--ff-only".to_string());
        }
        PullStrategy::Rebase => {
            let rebase = if pull_rebase_is_merges(ctx, &branch) {
                "--rebase=merges"
            } else {
                "--rebase"
            };
            args.push(rebase.to_string());
        }
        PullStrategy::Merge => {
            args.push("--no-rebase".to_string());
            args.push("--ff".to_string());
        }
    }
    args.push(pull_remote);
    args.push(merge);
    match run_network(ctx, args, opts) {
        Ok(()) => {
            if super::status::status(ctx).is_ok_and(|status| !status.conflicted.is_empty()) {
                return Ok(PullOutcome::AutostashConflicts);
            }
            let after = head_oid(ctx);
            if before.is_some() && before == after {
                Ok(PullOutcome::UpToDate)
            } else {
                Ok(match strategy {
                    PullStrategy::FastForward => PullOutcome::FastForward,
                    PullStrategy::Rebase => PullOutcome::Rebase,
                    PullStrategy::Merge => PullOutcome::Merge,
                })
            }
        }
        Err(GitError::Failed { code, stderr }) => {
            if strategy == PullStrategy::FastForward
                && is_non_fast_forward(&stderr)
                && let Some((ahead, behind)) = ahead_behind_upstream(ctx)
                && ahead > 0
                && behind > 0
            {
                return Err(GitError::Diverged { ahead, behind });
            }
            if in_progress::detect(ctx).is_some_and(|operation| {
                matches!(
                    operation.kind,
                    InProgressKind::Rebase | InProgressKind::Merge
                )
            }) {
                return Err(GitError::Conflict { stderr });
            }
            Err(GitError::Failed { code, stderr })
        }
        Err(other) => Err(other),
    }
}

/// Whether `branch.<branch>.rebase` or `pull.rebase` selects `merges`
/// (accepting the `m` shorthand, case-insensitive).
fn pull_rebase_is_merges(ctx: &RepositoryContext, branch: &str) -> bool {
    pull_rebase_value(ctx, Some(branch))
        .is_some_and(|value| matches!(value.trim().to_ascii_lowercase().as_str(), "merges" | "m"))
}

fn is_non_fast_forward(stderr: &str) -> bool {
    let lower = stderr.to_ascii_lowercase();
    lower.contains("not possible to fast-forward")
        || lower.contains("cannot fast-forward")
        || lower.contains("divergent branches")
        || lower.contains("reconcile divergent branches")
        || lower.contains("non-fast-forward")
}

/// The remote branch a push of `branch` to `remote` updates: the configured
/// upstream branch (`branch.<branch>.merge`, stripped of `refs/heads/`) when
/// that branch tracks `remote` and exists on it as a remote-tracking ref,
/// otherwise `branch`.
pub fn push_destination(
    ctx: &RepositoryContext,
    branch: &str,
    remote: &str,
) -> Result<String, GitError> {
    validate_branch(branch)?;
    validate_remote(remote)?;
    let configured_remote =
        branch_config_value(ctx, branch, "remote")?.filter(|configured| configured != ".");
    if configured_remote.as_deref() != Some(remote) {
        return Ok(branch.to_string());
    }
    let Some(merge) = branch_config_value(ctx, branch, "merge")? else {
        return Ok(branch.to_string());
    };
    let Some(destination) = merge.strip_prefix("refs/heads/") else {
        return Ok(branch.to_string());
    };
    if destination.is_empty() || validate_branch(destination).is_err() {
        return Ok(branch.to_string());
    }
    let tracking = format!("refs/remotes/{remote}/{destination}");
    let exists = GitCommand::read(
        &ctx.root,
        ["rev-parse", "--verify", "--quiet", tracking.as_str()],
    )
    .timeout(TIMEOUT_PROBE)
    .run()
    .is_ok_and(|out| !out.truncated);
    if exists {
        Ok(destination.to_string())
    } else {
        Ok(branch.to_string())
    }
}

/// Default push remote for `branch` in Git's order:
/// `branch.<branch>.pushRemote`, then `remote.pushDefault`, then
/// `branch.<branch>.remote` (unless `.`), then `origin` when configured.
pub fn default_push_remote(
    ctx: &RepositoryContext,
    branch: &str,
) -> Result<Option<String>, GitError> {
    validate_branch(branch)?;
    if let Some(remote) =
        branch_config_value(ctx, branch, "pushRemote")?.filter(|remote| remote != ".")
    {
        return Ok(Some(remote));
    }
    if let Some(remote) = config_value(ctx, "remote.pushDefault")? {
        return Ok(Some(remote));
    }
    if let Some(remote) = branch_config_value(ctx, branch, "remote")?.filter(|remote| remote != ".")
    {
        return Ok(Some(remote));
    }
    let list = remotes(ctx)?;
    Ok(list.into_iter().find(|remote| remote == "origin"))
}

/// Whether `push.default=upstream` (or `tracking`) prefers pushing to the
/// configured upstream branch instead of a same-named new branch.
pub fn push_prefers_upstream(ctx: &RepositoryContext) -> bool {
    config_value(ctx, "push.default")
        .ok()
        .flatten()
        .is_some_and(|value| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "upstream" | "tracking"
            )
        })
}

/// Push a single tag ref to `remote` without forcing and refuse mirror
/// remotes. Shared by [`super::tag::push_tag`].
pub(crate) fn push_tag_ref(
    ctx: &RepositoryContext,
    remote: &str,
    tag: &str,
    opts: &SyncOptions,
) -> Result<(), GitError> {
    validate_remote(remote)?;
    refuse_mirror_push(ctx, remote)?;
    let args = vec![
        "push".to_string(),
        "--no-follow-tags".to_string(),
        remote.to_string(),
        format!("refs/tags/{tag}:refs/tags/{tag}"),
    ];
    run_network(ctx, args, opts)
}

fn refuse_mirror_push(ctx: &RepositoryContext, remote: &str) -> Result<(), GitError> {
    if config_bool(ctx, &format!("remote.{remote}.mirror")) == Some(true) {
        return Err(failed(format!(
            "refusing to push to {remote}: remote.{remote}.mirror=true mirrors every ref and cannot be combined with a single-branch push — push from a terminal instead"
        )));
    }
    Ok(())
}

/// Push the current branch. Without an upstream, returns
/// [`GitError::NoUpstream`] unless `set_upstream` is true, in which case
/// `push -u <remote> <branch>` is used. Never forces.
pub fn push(
    ctx: &RepositoryContext,
    remote: Option<&str>,
    set_upstream: bool,
) -> Result<PushResult, GitError> {
    push_with(ctx, remote, set_upstream, &SyncOptions::default())
}

pub fn push_with(
    ctx: &RepositoryContext,
    remote: Option<&str>,
    set_upstream: bool,
    opts: &SyncOptions,
) -> Result<PushResult, GitError> {
    push_with_destination(ctx, remote, None, set_upstream, opts)
}

/// Push the current branch to an explicit destination branch (same as
/// `refs/heads/<branch>:refs/heads/<destination>`), or resolve the
/// destination from the upstream when `destination` is `None`.
pub fn push_with_destination(
    ctx: &RepositoryContext,
    remote: Option<&str>,
    destination: Option<&str>,
    set_upstream: bool,
    opts: &SyncOptions,
) -> Result<PushResult, GitError> {
    let branch = branch_name(ctx, "push")?.to_string();
    in_progress::refuse_in_progress(ctx, "push")?;
    let configured_remote =
        branch_config_value(ctx, &branch, "remote")?.filter(|remote| remote != ".");
    let list = remotes(ctx)?;
    let chosen_remote = match remote {
        Some(remote) => {
            validate_remote(remote)?;
            remote.to_string()
        }
        None => {
            if let Some(remote) = default_push_remote(ctx, &branch)? {
                validate_remote(&remote)?;
                remote
            } else if list.len() == 1 {
                list[0].clone()
            } else if list.len() > 1 {
                return Err(failed("multiple remotes configured; choose one"));
            } else {
                return Err(failed("no remotes configured"));
            }
        }
    };
    let has_upstream =
        configured_remote.is_some() && branch_config_value(ctx, &branch, "merge")?.is_some();
    if !set_upstream && !has_upstream {
        return Err(GitError::NoUpstream { branch });
    }
    let destination = match destination {
        Some(destination) => {
            validate_branch(destination)?;
            destination.to_string()
        }
        None => push_destination(ctx, &branch, &chosen_remote)?,
    };
    refuse_mirror_push(ctx, &chosen_remote)?;
    let mut args = vec!["push".to_string()];
    if set_upstream {
        args.push("-u".to_string());
    }
    args.push(chosen_remote.clone());
    args.push(format!("refs/heads/{branch}:refs/heads/{destination}"));
    match run_network(ctx, args, opts) {
        Ok(()) => Ok(PushResult {
            remote: chosen_remote,
            branch,
            destination,
            set_upstream,
        }),
        Err(GitError::Failed { code, stderr }) => {
            if is_push_rejected(&stderr) {
                Err(GitError::PushRejected { stderr })
            } else {
                Err(GitError::Failed { code, stderr })
            }
        }
        Err(other) => Err(other),
    }
}

fn is_push_rejected(stderr: &str) -> bool {
    let lower = stderr.to_ascii_lowercase();
    lower.contains("non-fast-forward")
        || lower.contains("fetch first")
        || lower.contains("updates were rejected")
}

#[cfg(test)]
mod tests {
    use super::pull_help_supports_no_all;

    #[test]
    fn pull_help_accepts_negatable_all_flag() {
        assert!(pull_help_supports_no_all(
            "    --no-all              fetch from all remotes"
        ));
        assert!(pull_help_supports_no_all(
            "    --[no-]all            fetch from all remotes"
        ));
        assert!(!pull_help_supports_no_all(
            "    --all                 fetch from all remotes"
        ));
    }
}
