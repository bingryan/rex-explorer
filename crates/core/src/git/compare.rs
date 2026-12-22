//! Change lists for comparing a commit with HEAD or the working tree.
//!
//! Both directions are read-only. The returned [`FileChange`] records use the
//! same parser/stats as commit detail (`git diff --name-status` + `--numstat`
//! with `-M -z`); the workspace pairs them with `DiffSide::Rev(base)` on the
//! old side and `DiffSide::Rev(HEAD)` or `DiffSide::WorkTree` on the new side.

use super::commit::parse_name_status;
use super::error::GitError;
use super::exec::{GitCommand, TIMEOUT_PROBE};
use super::repo::{Oid, RepositoryContext};
use super::status::{FileChange, apply_stats, parse_numstat};

/// What a commit is compared against.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompareTarget {
    /// Changes in HEAD relative to the base commit (`<base>..HEAD`).
    Head,
    /// Tracked working-tree changes relative to the base commit.
    WorkTree,
}

impl CompareTarget {
    pub fn label(self) -> &'static str {
        match self {
            CompareTarget::Head => "HEAD",
            CompareTarget::WorkTree => "working tree",
        }
    }
}

/// Resolve HEAD to a commit id, or `None` on an unborn branch.
pub fn head_oid(ctx: &RepositoryContext) -> Result<Option<Oid>, GitError> {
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
            let text = String::from_utf8_lossy(&out.stdout);
            Oid::new(text.trim()).map(Some)
        }
        Some(1)
            if !out.truncated
                && out.stdout.iter().all(|byte| byte.is_ascii_whitespace())
                && stderr.trim().is_empty() =>
        {
            Ok(None)
        }
        _ => Err(GitError::Failed { code, stderr }),
    }
}

fn run_diff(
    ctx: &RepositoryContext,
    base: &Oid,
    target: CompareTarget,
    mode: &str,
) -> Result<Vec<u8>, GitError> {
    let mut args: Vec<String> = vec![
        "diff".to_string(),
        "--no-color".to_string(),
        "-M".to_string(),
        "-z".to_string(),
        mode.to_string(),
        base.as_str().to_string(),
    ];
    if target == CompareTarget::Head {
        let head = head_oid(ctx)?.ok_or_else(|| GitError::Failed {
            code: None,
            stderr: "HEAD has no commits yet".to_string(),
        })?;
        args.push(head.as_str().to_string());
    }
    args.push("--".to_string());
    let out = GitCommand::read(&ctx.root, args).run()?;
    if out.truncated {
        return Err(GitError::Parse {
            what: "compare",
            detail: "diff output truncated".to_string(),
        });
    }
    Ok(out.stdout)
}

/// List the changed files between `base` and HEAD or the working tree.
/// Renames are detected (`-M`); line stats are attached when git reports
/// them. Untracked files are not part of a working-tree compare.
pub fn compare_changes(
    ctx: &RepositoryContext,
    base: &Oid,
    target: CompareTarget,
) -> Result<Vec<FileChange>, GitError> {
    let name_status = run_diff(ctx, base, target, "--name-status")?;
    let numstat = run_diff(ctx, base, target, "--numstat")?;
    let mut files = parse_name_status(&name_status)?;
    let stats = parse_numstat(&numstat)?;
    apply_stats(&mut files, &stats);
    Ok(files)
}

// ---------------------------------------------------------------------------
// Branch comparison: reachability, merge-base diff, direct diff.
// ---------------------------------------------------------------------------

use super::commit::{GitCommit, LOG_FORMAT, parse_log_output};

/// Commit-list page size for branch comparison.
pub const COMPARE_PAGE_SIZE: usize = 200;

/// Query for [`compare_with`]: two refs plus which commit-list page to load.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BranchCompareQuery<'a> {
    pub base: &'a str,
    pub target: &'a str,
    pub page: usize,
    pub limit: usize,
}

/// Three separately labelled results for `base` vs `target`:
///
/// 1. reachability (`ahead` = commits in target not base, `behind` = commits
///    in base not target) plus the two paged commit lists;
/// 2. the merge-base diff (what target adds relative to the merge base);
/// 3. the direct tip-vs-tip diff.
///
/// When the histories are unrelated (`merge_base == None`) the merge-base
/// diff is absent and only the direct diff is populated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchCompare {
    pub base: Oid,
    pub target: Oid,
    pub base_label: String,
    pub target_label: String,
    /// Commits reachable from `target` but not `base` (target is ahead).
    pub ahead: u32,
    /// Commits reachable from `base` but not `target` (target is behind).
    pub behind: u32,
    pub merge_base: Option<Oid>,
    /// Target relative to the merge base (`base...target`), absent when the
    /// histories have no merge base.
    pub merge_base_changes: Option<Vec<FileChange>>,
    /// Tip vs tip (`base target`).
    pub direct_changes: Vec<FileChange>,
    /// `base..target` commits, newest first.
    pub target_only: Vec<GitCommit>,
    /// `target..base` commits, newest first.
    pub base_only: Vec<GitCommit>,
    pub target_only_has_more: bool,
    pub base_only_has_more: bool,
}

/// Resolve a branch/tag/ref name to a commit id. Refs starting with `-` are
/// treated as revisions (`--end-of-options`), never as git options.
pub fn resolve_compare_ref(ctx: &RepositoryContext, reference: &str) -> Result<Oid, GitError> {
    let reference = reference.trim();
    if reference.is_empty() {
        return Err(GitError::Parse {
            what: "ref",
            detail: "empty ref".to_string(),
        });
    }
    let spec = format!("{reference}^{{commit}}");
    let out = GitCommand::read(
        &ctx.root,
        ["rev-parse", "--verify", "--end-of-options", spec.as_str()],
    )
    .timeout(TIMEOUT_PROBE)
    .run()?;
    if out.truncated {
        return Err(GitError::Parse {
            what: "ref",
            detail: "rev-parse output truncated".to_string(),
        });
    }
    Oid::new(String::from_utf8_lossy(&out.stdout).trim())
}

fn compare_diff(
    ctx: &RepositoryContext,
    left: &Oid,
    right: &Oid,
    merge_base: bool,
) -> Result<Vec<FileChange>, GitError> {
    let run = |mode: &str| -> Result<Vec<u8>, GitError> {
        let mut args = vec![
            "diff".to_string(),
            "--no-color".to_string(),
            "--no-ext-diff".to_string(),
            "-M".to_string(),
            "-z".to_string(),
            mode.to_string(),
        ];
        if merge_base {
            args.push(format!("{}...{}", left.as_str(), right.as_str()));
        } else {
            args.push(left.as_str().to_string());
            args.push(right.as_str().to_string());
        }
        args.push("--".to_string());
        let out = GitCommand::read(&ctx.root, args).run()?;
        if out.truncated {
            return Err(GitError::Parse {
                what: "compare",
                detail: "diff output truncated".to_string(),
            });
        }
        Ok(out.stdout)
    };
    let name_status = run("--name-status")?;
    let numstat = run("--numstat")?;
    let mut files = parse_name_status(&name_status)?;
    let stats = parse_numstat(&numstat)?;
    apply_stats(&mut files, &stats);
    Ok(files)
}

fn merge_base(ctx: &RepositoryContext, base: &Oid, target: &Oid) -> Result<Option<Oid>, GitError> {
    let (code, out, stderr) =
        GitCommand::read(&ctx.root, ["merge-base", base.as_str(), target.as_str()])
            .run_unchecked()?;
    match code {
        Some(0) => {
            if out.truncated {
                return Err(GitError::Parse {
                    what: "merge-base",
                    detail: "merge-base output truncated".to_string(),
                });
            }
            let line = String::from_utf8_lossy(&out.stdout);
            let line = line.trim();
            if line.is_empty() {
                return Err(GitError::Parse {
                    what: "merge-base",
                    detail: "empty merge-base output".to_string(),
                });
            }
            Oid::new(line.lines().next().unwrap_or("")).map(Some)
        }
        Some(1) => Ok(None),
        _ => Err(GitError::Failed { code, stderr }),
    }
}

fn reachability_counts(
    ctx: &RepositoryContext,
    base: &Oid,
    target: &Oid,
) -> Result<(u32, u32), GitError> {
    let range = format!("{}...{}", base.as_str(), target.as_str());
    let out = GitCommand::read(
        &ctx.root,
        ["rev-list", "--left-right", "--count", range.as_str()],
    )
    .run()?;
    if out.truncated {
        return Err(GitError::Parse {
            what: "compare",
            detail: "rev-list output truncated".to_string(),
        });
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut parts = text.split_whitespace();
    let behind = parts
        .next()
        .and_then(|value| value.parse::<u32>().ok())
        .ok_or_else(|| GitError::Parse {
            what: "compare",
            detail: "invalid left-right count".to_string(),
        })?;
    let ahead = parts
        .next()
        .and_then(|value| value.parse::<u32>().ok())
        .ok_or_else(|| GitError::Parse {
            what: "compare",
            detail: "invalid left-right count".to_string(),
        })?;
    Ok((ahead, behind))
}

fn commit_list(
    ctx: &RepositoryContext,
    range: &str,
    skip: usize,
    limit: usize,
) -> Result<(Vec<GitCommit>, bool), GitError> {
    let fetch = limit.saturating_add(1);
    let mut args: Vec<String> = vec![
        "log".to_string(),
        "--no-show-signature".to_string(),
        "--date-order".to_string(),
        "-z".to_string(),
        LOG_FORMAT.to_string(),
        "-n".to_string(),
        fetch.to_string(),
    ];
    if skip > 0 {
        args.push("--skip".to_string());
        args.push(skip.to_string());
    }
    args.push(range.to_string());
    args.push("--".to_string());
    let out = GitCommand::read(&ctx.root, args).run()?;
    if out.truncated {
        return Err(GitError::Parse {
            what: "compare",
            detail: "commit list truncated".to_string(),
        });
    }
    let mut commits = parse_log_output(&out.stdout)?;
    let has_more = commits.len() > limit;
    commits.truncate(limit);
    Ok((commits, has_more))
}

/// One page of the two commit lists for an already-resolved comparison.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchComparePage {
    /// `base..target` commits, newest first.
    pub target_only: Vec<GitCommit>,
    /// `target..base` commits, newest first.
    pub base_only: Vec<GitCommit>,
    pub target_only_has_more: bool,
    pub base_only_has_more: bool,
}

/// Page only the commit lists for resolved revisions; counts, merge-base and
/// diffs belong to the initial comparison and are not recomputed here.
pub fn compare_commit_page(
    ctx: &RepositoryContext,
    base: &Oid,
    target: &Oid,
    page: usize,
    limit: usize,
) -> Result<BranchComparePage, GitError> {
    let skip = page.saturating_mul(limit);
    let target_range = format!("{}..{}", base.as_str(), target.as_str());
    let base_range = format!("{}..{}", target.as_str(), base.as_str());
    let (target_only, target_only_has_more) = commit_list(ctx, &target_range, skip, limit)?;
    let (base_only, base_only_has_more) = commit_list(ctx, &base_range, skip, limit)?;
    Ok(BranchComparePage {
        target_only,
        base_only,
        target_only_has_more,
        base_only_has_more,
    })
}

/// Compare two refs with explicit page/limit (see [`BranchCompareQuery`]).
pub fn compare_with(
    ctx: &RepositoryContext,
    query: BranchCompareQuery<'_>,
) -> Result<BranchCompare, GitError> {
    let base = resolve_compare_ref(ctx, query.base)?;
    let target = resolve_compare_ref(ctx, query.target)?;
    let (ahead, behind) = reachability_counts(ctx, &base, &target)?;
    let merge_base = merge_base(ctx, &base, &target)?;
    let merge_base_changes = match &merge_base {
        Some(merge_base) => Some(compare_diff(ctx, merge_base, &target, true)?),
        None => None,
    };
    let direct_changes = compare_diff(ctx, &base, &target, false)?;
    let lists = compare_commit_page(ctx, &base, &target, query.page, query.limit)?;
    let target_only = lists.target_only;
    let base_only = lists.base_only;
    let target_only_has_more = lists.target_only_has_more;
    let base_only_has_more = lists.base_only_has_more;
    Ok(BranchCompare {
        base_label: query.base.trim().to_string(),
        target_label: query.target.trim().to_string(),
        base,
        target,
        ahead,
        behind,
        merge_base,
        merge_base_changes,
        direct_changes,
        target_only,
        base_only,
        target_only_has_more,
        base_only_has_more,
    })
}

/// Compare two refs: reachability, merge-base diff, and direct diff.
pub fn compare(
    ctx: &RepositoryContext,
    base: &str,
    target: &str,
) -> Result<BranchCompare, GitError> {
    compare_with(
        ctx,
        BranchCompareQuery {
            base,
            target,
            page: 0,
            limit: COMPARE_PAGE_SIZE,
        },
    )
}
