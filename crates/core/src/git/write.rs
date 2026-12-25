//! Working-tree writes: stage, unstage, discard tracked paths, and commit.
//!
//! Every operation runs through the bounded [`GitCommand`] executor with
//! [`GitAccess::Write`] and the 30 s write timeout. Paths are re-validated as
//! [`RepoPath`] and stay under the repository root; they are always passed
//! after `--`. `discard` never touches untracked or unknown paths and never
//! calls `git clean`.

use std::collections::HashSet;
use std::ffi::OsString;
use std::path::Component;

use super::error::GitError;
use super::exec::{GitCommand, GitOutput, TIMEOUT_PROBE, TIMEOUT_QUERY};
use super::in_progress;
use super::repo::{Oid, RepoPath, RepositoryContext};
use super::status;

fn failed(message: impl Into<String>) -> GitError {
    GitError::Failed {
        code: None,
        stderr: message.into(),
    }
}

/// Git's empty tree object id (SHA-1 repositories, the only object ids the
/// domain model accepts).
const EMPTY_TREE_OID: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";

fn parse_oid_output(what: &'static str, out: &GitOutput) -> Result<Oid, GitError> {
    if out.truncated {
        return Err(GitError::Parse {
            what,
            detail: format!("{what} output truncated"),
        });
    }
    Oid::new(&String::from_utf8_lossy(&out.stdout))
}

/// Fingerprint of the staged index entries (`git ls-files -s -z`), read-only
/// (no index lock, no index rewrite). Comparing this under the lock catches
/// staged-content edits that leave the path list unchanged.
fn staged_fingerprint(ctx: &RepositoryContext) -> Result<String, GitError> {
    let out = GitCommand::read(&ctx.root, ["ls-files", "-s", "-z"])
        .timeout(TIMEOUT_QUERY)
        .run()?;
    if out.truncated {
        return Err(GitError::Parse {
            what: "staged fingerprint",
            detail: "ls-files output truncated".to_string(),
        });
    }
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in &out.stdout {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    Ok(format!("{hash:016x}"))
}

/// Whether the index matches HEAD (`git diff --cached --quiet HEAD`),
/// read-only. `Ok(true)` means nothing is staged relative to HEAD.
fn staged_matches_head(ctx: &RepositoryContext) -> Result<bool, GitError> {
    let (code, _, stderr) = GitCommand::read(&ctx.root, ["diff", "--cached", "--quiet", "HEAD"])
        .timeout(TIMEOUT_QUERY)
        .run_unchecked()?;
    match code {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(GitError::Failed { code, stderr }),
    }
}

fn commit_tree_oid(ctx: &RepositoryContext, oid: &Oid) -> Result<Oid, GitError> {
    let expression = format!("{oid}^{{tree}}");
    let out = GitCommand::read(&ctx.root, ["rev-parse", "--verify", &expression])
        .timeout(TIMEOUT_PROBE)
        .run()?;
    parse_oid_output("commit tree", &out)
}

fn commit_parents(ctx: &RepositoryContext, oid: &Oid) -> Result<Vec<Oid>, GitError> {
    let out = GitCommand::read(
        &ctx.root,
        ["rev-list", "--parents", "-n", "1", oid.as_str()],
    )
    .timeout(TIMEOUT_PROBE)
    .run()?;
    if out.truncated {
        return Err(GitError::Parse {
            what: "head parents",
            detail: "rev-list output truncated".to_string(),
        });
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut tokens = text.split_whitespace();
    if tokens.next().is_none() {
        return Err(GitError::Parse {
            what: "head parents",
            detail: "empty rev-list output".to_string(),
        });
    }
    let mut parents = Vec::new();
    for token in tokens {
        parents.push(Oid::new(token)?);
    }
    Ok(parents)
}

/// Whether a commit is an empty commit: its tree matches its parent's tree,
/// or, for a root commit, the empty tree.
fn commit_is_empty(ctx: &RepositoryContext, oid: &Oid, tree: &Oid) -> Result<bool, GitError> {
    match commit_parents(ctx, oid)?.first() {
        Some(parent) => Ok(commit_tree_oid(ctx, parent)? == *tree),
        None => Ok(tree.as_str() == EMPTY_TREE_OID),
    }
}

/// Re-validate every path and ensure it resolves under the repository root.
pub(crate) fn validated_paths(
    ctx: &RepositoryContext,
    paths: &[RepoPath],
) -> Result<Vec<OsString>, GitError> {
    if paths.is_empty() {
        return Err(failed("no paths specified"));
    }
    let root = ctx.root.as_path();
    let mut out = Vec::with_capacity(paths.len());
    for path in paths {
        let checked = RepoPath::new(path.as_path())?;
        let relative = checked.as_path();
        if relative.components().any(|component| {
            matches!(
                component,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        }) {
            return Err(GitError::Parse {
                what: "repo path",
                detail: format!("path escapes the repository: {}", path.display_lossy()),
            });
        }
        let full = root.join(relative);
        if !full.starts_with(root) {
            return Err(GitError::Parse {
                what: "repo path",
                detail: format!("path escapes the repository: {}", path.display_lossy()),
            });
        }
        out.push(relative.as_os_str().to_os_string());
    }
    Ok(out)
}

fn run_write(
    ctx: &RepositoryContext,
    args: Vec<OsString>,
    stdin: Option<Vec<u8>>,
) -> Result<(), GitError> {
    let mut command = GitCommand::write(&ctx.root, args);
    if let Some(bytes) = stdin {
        command = command.stdin(bytes);
    }
    command.run().map(|_| ())
}

fn history_args(
    operation: &str,
    oid: &Oid,
    mainline: Option<u32>,
) -> Result<Vec<OsString>, GitError> {
    if mainline == Some(0) {
        return Err(failed("mainline parent must be 1 or greater"));
    }
    let mut args: Vec<OsString> = vec![OsString::from(operation), OsString::from("--no-edit")];
    if let Some(mainline) = mainline {
        args.push(OsString::from("-m"));
        args.push(OsString::from(mainline.to_string()));
    }
    args.push(OsString::from(oid.as_str()));
    Ok(args)
}

/// Run a history action and classify a failure as [`GitError::Conflict`]
/// whenever the operation's state file exists afterwards. The state file,
/// not only stderr text, decides that the repository is left mid-operation.
fn run_history_action(
    ctx: &RepositoryContext,
    args: Vec<OsString>,
    expected: in_progress::InProgressKind,
) -> Result<(), GitError> {
    match GitCommand::write(&ctx.root, args).run() {
        Ok(_) => Ok(()),
        Err(GitError::Failed { code, stderr }) => {
            if in_progress::detect(ctx).is_some_and(|operation| operation.kind == expected) {
                if in_progress::is_empty_operation(ctx).unwrap_or(false) {
                    Err(GitError::Empty {
                        operation: expected.command().to_string(),
                    })
                } else {
                    Err(GitError::Conflict { stderr })
                }
            } else {
                Err(GitError::Failed { code, stderr })
            }
        }
        Err(other) => Err(other),
    }
}

/// Revert `oid` with `git revert --no-edit` (no editor ever opens). Merge
/// commits require `mainline` (the 1-based parent number, `-m <n>`).
/// Refused while another operation is in progress.
pub fn revert(ctx: &RepositoryContext, oid: &Oid, mainline: Option<u32>) -> Result<(), GitError> {
    in_progress::refuse_in_progress(ctx, "revert")?;
    let args = history_args("revert", oid, mainline)?;
    run_history_action(ctx, args, in_progress::InProgressKind::Revert)
}

/// Cherry-pick `oid` with `git cherry-pick --no-edit`. Merge commits require
/// `mainline` (`-m <n>`). Refused while another operation is in progress.
pub fn cherry_pick(
    ctx: &RepositoryContext,
    oid: &Oid,
    mainline: Option<u32>,
) -> Result<(), GitError> {
    in_progress::refuse_in_progress(ctx, "cherry-pick")?;
    let args = history_args("cherry-pick", oid, mainline)?;
    run_history_action(ctx, args, in_progress::InProgressKind::CherryPick)
}

/// Switch to an existing branch with `git switch <branch>` (never forced;
/// git decides whether local changes can be carried). Refused while another
/// operation is in progress.
pub fn checkout_branch(ctx: &RepositoryContext, branch: &str) -> Result<(), GitError> {
    let trimmed = branch.trim();
    if trimmed.is_empty() {
        return Err(failed("branch name is empty"));
    }
    if trimmed.starts_with('-') {
        return Err(failed(format!("invalid branch name: {branch}")));
    }
    in_progress::refuse_in_progress(ctx, "checkout")?;
    run_write(
        ctx,
        vec![
            OsString::from("switch"),
            OsString::from("--"),
            OsString::from(trimmed),
        ],
        None,
    )
}

/// Detached checkout of a commit with `git switch --detach <oid>` (never
/// forced; git decides whether local changes can be carried). Refused while
/// another operation is in progress.
pub fn checkout_detached(ctx: &RepositoryContext, oid: &Oid) -> Result<(), GitError> {
    in_progress::refuse_in_progress(ctx, "checkout")?;
    run_write(
        ctx,
        vec![
            OsString::from("switch"),
            OsString::from("--detach"),
            OsString::from("--"),
            OsString::from(oid.as_str()),
        ],
        None,
    )
}

fn path_command(head: &[&str], paths: &[OsString]) -> Vec<OsString> {
    let mut args: Vec<OsString> = head.iter().map(OsString::from).collect();
    args.push(OsString::from("--"));
    args.extend(paths.iter().cloned());
    args
}

/// Stage the given paths (`git add -- <paths>`).
pub fn stage(ctx: &RepositoryContext, paths: &[RepoPath]) -> Result<(), GitError> {
    let validated = validated_paths(ctx, paths)?;
    run_write(ctx, path_command(&["add"], &validated), None)
}

/// Probe HEAD at write time: a context captured at discovery can be stale
/// after the pane commits, and picking `rm --cached` on a born HEAD would
/// stage a deletion.
fn head_is_unborn(root: &std::path::Path) -> Result<bool, GitError> {
    let (code, out, stderr) = GitCommand::read(root, ["rev-parse", "--verify", "--quiet", "HEAD"])
        .timeout(TIMEOUT_PROBE)
        .run_unchecked()?;
    match code {
        Some(0) => Ok(false),
        Some(1)
            if !out.truncated
                && out.stdout.iter().all(|byte| byte.is_ascii_whitespace())
                && stderr.trim().is_empty() =>
        {
            Ok(true)
        }
        _ => Err(GitError::Failed { code, stderr }),
    }
}

/// Unstage the given paths. On an unborn HEAD `git restore --staged` has no
/// HEAD to restore from, so the index entries are removed with `rm --cached`.
pub fn unstage(ctx: &RepositoryContext, paths: &[RepoPath]) -> Result<(), GitError> {
    let validated = validated_paths(ctx, paths)?;
    let args = if head_is_unborn(&ctx.root)? {
        path_command(&["rm", "--cached"], &validated)
    } else {
        path_command(&["restore", "--staged"], &validated)
    };
    run_write(ctx, args, None)
}

/// Discard working-tree changes for tracked paths
/// (`git restore --worktree -- <paths>`). Untracked and unknown paths are
/// refused with an error; `git clean` is never called.
pub fn discard(ctx: &RepositoryContext, paths: &[RepoPath]) -> Result<(), GitError> {
    let validated = validated_paths(ctx, paths)?;
    // Re-read status immediately before writing so an untracked path can
    // never reach `restore` and an unknown path is an error, not a no-op.
    let current = status::status(ctx)?;
    let untracked: HashSet<&RepoPath> = current.untracked.iter().collect();
    for path in paths {
        let checked = RepoPath::new(path.as_path())?;
        if untracked.contains(&checked) {
            return Err(failed(format!(
                "refusing to discard untracked path: {}",
                checked.display_lossy()
            )));
        }
        let tracked = current
            .staged
            .iter()
            .chain(current.unstaged.iter())
            .any(|change| change.path == checked || change.old_path.as_ref() == Some(&checked))
            || current
                .conflicted
                .iter()
                .any(|conflict| conflict == &checked);
        if !tracked {
            return Err(failed(format!(
                "refusing to discard unknown path: {}",
                checked.display_lossy()
            )));
        }
    }
    run_write(
        ctx,
        path_command(&["restore", "--worktree"], &validated),
        None,
    )
}

/// Fresh facts about the current HEAD used to decide whether `Amend…` can be
/// offered. `Detached` is allowed (the UI warns), merges and published
/// commits (reachable from a remote-tracking ref, upstream, or tagged) are
/// not amendable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AmendInfo {
    pub head: Oid,
    pub message: String,
    pub detached: bool,
    pub merge: bool,
    /// HEAD is published: reachable from a remote-tracking ref or upstream,
    /// or pointed at by a local tag.
    pub pushed: bool,
    /// First tag pointing at HEAD, if any. Any tag makes HEAD published; tags
    /// on a remote are not tracked locally.
    pub tag: Option<String>,
    /// Paths staged in the index (sorted), folded into the amended commit.
    pub staged: Vec<RepoPath>,
    /// Fingerprint of the staged index entries (`git ls-files -s -z`).
    pub staged_fingerprint: String,
}

impl AmendInfo {
    /// Why amending this HEAD is refused because it is published (tagged or
    /// reachable from a remote), if it is.
    pub fn published_reason(&self) -> Option<String> {
        if let Some(tag) = &self.tag {
            Some(format!(
                "HEAD is tagged ({tag}) — amending would leave the tag on the old commit"
            ))
        } else if self.pushed {
            Some("already pushed — amending would require a force push".to_string())
        } else {
            None
        }
    }

    /// Snapshot of the dialog-time facts that [`amend`] re-checks under the
    /// repository lock.
    pub fn expectation(&self) -> AmendExpectation {
        AmendExpectation {
            head: self.head.clone(),
            detached: self.detached,
            staged_fingerprint: self.staged_fingerprint.clone(),
        }
    }
}

/// Facts captured when the user confirmed the amend dialog; re-checked under
/// the repository lock so a race aborts instead of silently rewriting HEAD
/// with a different detached state or staged tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AmendExpectation {
    pub head: Oid,
    pub detached: bool,
    /// Staged index fingerprint (`git ls-files -s -z`) at dialog time.
    pub staged_fingerprint: String,
}

/// Resolve HEAD's commit id, or `None` on an unborn branch.
fn resolve_head_oid(ctx: &RepositoryContext) -> Result<Option<Oid>, GitError> {
    let (code, out, stderr) =
        GitCommand::read(&ctx.root, ["rev-parse", "--verify", "--quiet", "HEAD"])
            .timeout(TIMEOUT_PROBE)
            .run_unchecked()?;
    match code {
        Some(0) => {
            if out.truncated {
                return Err(GitError::Parse {
                    what: "head",
                    detail: "rev-parse output truncated".to_string(),
                });
            }
            let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
            Oid::new(&text).map(Some)
        }
        Some(1) | Some(128) => Ok(None),
        _ => Err(GitError::Failed { code, stderr }),
    }
}

fn head_is_detached(ctx: &RepositoryContext) -> Result<bool, GitError> {
    let (code, _, stderr) = GitCommand::read(&ctx.root, ["symbolic-ref", "--quiet", "HEAD"])
        .timeout(TIMEOUT_PROBE)
        .run_unchecked()?;
    match code {
        Some(0) => Ok(false),
        Some(1) => Ok(true),
        _ => Err(GitError::Failed { code, stderr }),
    }
}

fn head_message_for(ctx: &RepositoryContext, oid: &Oid) -> Result<String, GitError> {
    let out = GitCommand::read(
        &ctx.root,
        [
            "show",
            "--no-show-signature",
            "-s",
            "--format=%B",
            oid.as_str(),
        ],
    )
    .timeout(TIMEOUT_QUERY)
    .run()?;
    if out.truncated {
        return Err(GitError::Parse {
            what: "head message",
            detail: "show output truncated".to_string(),
        });
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .trim_end_matches('\n')
        .to_string())
}

fn head_is_merge_oid(ctx: &RepositoryContext, oid: &Oid) -> Result<bool, GitError> {
    Ok(commit_parents(ctx, oid)?.len() > 1)
}

/// First tag pointing at `oid` (`git tag --points-at`), if any.
fn head_tag_at_oid(ctx: &RepositoryContext, oid: &Oid) -> Result<Option<String>, GitError> {
    let out = GitCommand::read(&ctx.root, ["tag", "--points-at", oid.as_str()])
        .timeout(TIMEOUT_PROBE)
        .run()?;
    if out.truncated {
        return Err(GitError::Parse {
            what: "tags",
            detail: "tag --points-at output truncated".to_string(),
        });
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_string))
}

/// Paths staged in the index, sorted for set comparison.
fn staged_paths(ctx: &RepositoryContext) -> Result<Vec<RepoPath>, GitError> {
    let mut paths: Vec<RepoPath> = status::status(ctx)?
        .staged
        .into_iter()
        .map(|change| change.path)
        .collect();
    paths.sort();
    Ok(paths)
}

/// Whether HEAD is published, plus its tag if any. Published means reachable
/// from any remote-tracking branch, reachable from the configured upstream,
/// or pointed at by a local tag (remote tags are not tracked locally).
/// Published commits stay amendable only in a terminal (force push); the
/// workspace never offers that.
fn head_publish_state(
    ctx: &RepositoryContext,
    oid: &Oid,
) -> Result<(bool, Option<String>), GitError> {
    let tag = head_tag_at_oid(ctx, oid)?;
    let out = GitCommand::read(&ctx.root, ["branch", "-r", "--contains", oid.as_str()])
        .timeout(TIMEOUT_QUERY)
        .run()?;
    if out.truncated {
        return Err(GitError::Parse {
            what: "remote branches",
            detail: "branch -r output truncated".to_string(),
        });
    }
    if !String::from_utf8_lossy(&out.stdout).trim().is_empty() {
        return Ok((true, tag));
    }
    // Check the configured upstream explicitly too: it can point outside
    // refs/remotes (for example a local branch or a non-standard refspec).
    let (code, upstream, stderr) = GitCommand::read(
        &ctx.root,
        ["rev-parse", "--verify", "--quiet", "@{upstream}"],
    )
    .timeout(TIMEOUT_PROBE)
    .run_unchecked()?;
    let upstream_pushed = match code {
        Some(0) => {
            if upstream.truncated {
                return Err(GitError::Parse {
                    what: "upstream",
                    detail: "rev-parse output truncated".to_string(),
                });
            }
            let (code, _, stderr) = GitCommand::read(
                &ctx.root,
                ["merge-base", "--is-ancestor", oid.as_str(), "@{upstream}"],
            )
            .timeout(TIMEOUT_QUERY)
            .run_unchecked()?;
            match code {
                Some(0) => true,
                Some(1) => false,
                _ => return Err(GitError::Failed { code, stderr }),
            }
        }
        Some(1) | Some(128) => false,
        _ => return Err(GitError::Failed { code, stderr }),
    };
    Ok((upstream_pushed || tag.is_some(), tag))
}

/// Fresh availability facts for amending the last commit. `Ok(None)` means
/// HEAD is unborn.
pub fn amend_info(ctx: &RepositoryContext) -> Result<Option<AmendInfo>, GitError> {
    let Some(head) = resolve_head_oid(ctx)? else {
        return Ok(None);
    };
    let message = head_message_for(ctx, &head)?;
    let detached = head_is_detached(ctx)?;
    let merge = head_is_merge_oid(ctx, &head)?;
    let (pushed, tag) = head_publish_state(ctx, &head)?;
    let staged = staged_paths(ctx)?;
    let staged_fingerprint = staged_fingerprint(ctx)?;
    Ok(Some(AmendInfo {
        head,
        message,
        detached,
        merge,
        pushed,
        tag,
        staged,
        staged_fingerprint,
    }))
}

/// Amend the last commit with `message` on stdin (`git commit --amend -F -`).
/// No staged changes are required; if something is staged it joins the amended
/// commit. The author is kept (`--no-reset-author`). All availability checks
/// run again here, under the caller's repository lock: `expected.head` must
/// still be HEAD (otherwise "HEAD changed, confirm again"), the repository
/// must have no in-progress operation, HEAD must not be a merge or published
/// (remote-tracking ref, upstream, or tag), the detached state and staged
/// index fingerprint must still match the dialog (otherwise "… changed,
/// confirm again"), and the
/// commit is created with `--cleanup=whitespace` so `commit.cleanup=strip`
/// cannot drop `#` lines typed by the user. A message-only amend of an empty
/// HEAD commit (tree matching the parent or the empty tree) passes
/// `--allow-empty`; no other amend does.
pub fn amend(
    ctx: &RepositoryContext,
    message: &str,
    expected: &AmendExpectation,
) -> Result<(), GitError> {
    if message.trim().is_empty() {
        return Err(failed("commit message is empty"));
    }
    in_progress::refuse_in_progress(ctx, "amend")?;
    let Some(current) = resolve_head_oid(ctx)? else {
        return Err(failed("cannot amend: HEAD has no commits yet"));
    };
    if current != expected.head {
        return Err(failed("HEAD changed, confirm again"));
    }
    if head_is_merge_oid(ctx, &current)? {
        return Err(failed("cannot amend a merge commit"));
    }
    let (pushed, tag) = head_publish_state(ctx, &current)?;
    if let Some(tag) = tag {
        return Err(failed(format!(
            "HEAD is tagged ({tag}) — amending would leave the tag on the old commit"
        )));
    }
    if pushed {
        return Err(failed(
            "already pushed — amending would require a force push",
        ));
    }
    if head_is_detached(ctx)? != expected.detached {
        return Err(failed("HEAD detached state changed, confirm again"));
    }
    let current_fingerprint = staged_fingerprint(ctx)?;
    if current_fingerprint != expected.staged_fingerprint {
        return Err(failed("staged changes changed, confirm again"));
    }
    let head_tree = commit_tree_oid(ctx, &current)?;
    let allow_empty = staged_matches_head(ctx)? && commit_is_empty(ctx, &current, &head_tree)?;
    let mut args = vec![
        OsString::from("commit"),
        OsString::from("--amend"),
        OsString::from("--no-reset-author"),
        OsString::from("--cleanup=whitespace"),
    ];
    if allow_empty {
        args.push(OsString::from("--allow-empty"));
    }
    args.push(OsString::from("-F"));
    args.push(OsString::from("-"));
    run_write(ctx, args, Some(message.as_bytes().to_vec()))
}

/// Commit the staged index with `message` on stdin (`git commit -F -`).
/// Empty/whitespace messages and an empty index are refused; hook and
/// conflict failures surface as [`GitError`] with their stderr intact.
pub fn commit(ctx: &RepositoryContext, message: &str) -> Result<(), GitError> {
    if message.trim().is_empty() {
        return Err(failed("commit message is empty"));
    }
    // `diff --cached --quiet` exits 0 when nothing is staged and 1 when
    // there are staged changes. Anything else is a real error to surface.
    match GitCommand::read(&ctx.root, ["diff", "--cached", "--quiet"]).run() {
        Ok(_) => return Err(failed("nothing staged")),
        Err(GitError::Failed { code: Some(1), .. }) => {}
        Err(err) => return Err(err),
    }
    run_write(
        ctx,
        vec![
            OsString::from("commit"),
            OsString::from("--cleanup=whitespace"),
            OsString::from("-F"),
            OsString::from("-"),
        ],
        Some(message.as_bytes().to_vec()),
    )
}
