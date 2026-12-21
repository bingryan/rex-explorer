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
