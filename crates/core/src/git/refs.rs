//! Branches, remote branches, tags (annotated tags peeled to commits), and
//! stashes.

use super::error::GitError;
use super::exec::{GitCommand, TIMEOUT_PROBE};
use super::repo::{Oid, RepositoryContext};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefKind {
    Head,
    LocalBranch,
    RemoteBranch,
    Tag,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitRef {
    pub name: String,
    pub kind: RefKind,
    pub target: Oid,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitStash {
    pub name: String,
    pub author_time: i64,
    pub subject: String,
}

fn head_oid(ctx: &RepositoryContext) -> Result<Option<Oid>, GitError> {
    match GitCommand::read(&ctx.root, ["rev-parse", "--verify", "--quiet", "HEAD"])
        .timeout(TIMEOUT_PROBE)
        .run()
    {
        Ok(out) if !out.truncated => {
            let text = String::from_utf8_lossy(&out.stdout);
            let trimmed = text.trim();
            if trimmed.is_empty() {
                Ok(None)
            } else {
                Ok(Some(Oid::new(trimmed)?))
            }
        }
        Ok(_) => Ok(None),
        Err(GitError::Failed { .. }) => Ok(None),
        Err(err) => Err(err),
    }
}

/// All refs: HEAD (when it resolves), local branches, remote branches (HEAD
/// symrefs skipped), and tags peeled to their target commit.
pub fn refs(ctx: &RepositoryContext) -> Result<Vec<GitRef>, GitError> {
    let out = GitCommand::read(
        &ctx.root,
        [
            "for-each-ref",
            "--format=%(refname)%1f%(objectname)%1f%(*objectname)",
            "refs/heads",
            "refs/remotes",
            "refs/tags",
        ],
    )
    .run()?;
    if out.truncated {
        return Err(GitError::Parse {
            what: "refs",
            detail: "for-each-ref output truncated".to_string(),
        });
    }
    let mut refs = Vec::new();
    if let Some(target) = head_oid(ctx)? {
        refs.push(GitRef {
            name: "HEAD".to_string(),
            kind: RefKind::Head,
            target,
        });
    }
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        if line.is_empty() {
            continue;
        }
        let mut parts = line.split('\x1f');
        let refname = parts.next().unwrap_or("");
        let objectname = parts.next().unwrap_or("");
        let peeled = parts.next().unwrap_or("");
        let (name, kind, target) = if let Some(name) = refname.strip_prefix("refs/heads/") {
            (name, RefKind::LocalBranch, objectname)
        } else if let Some(name) = refname.strip_prefix("refs/remotes/") {
            if name.ends_with("/HEAD") {
                continue;
            }
            (name, RefKind::RemoteBranch, objectname)
        } else if let Some(name) = refname.strip_prefix("refs/tags/") {
            let target = if peeled.is_empty() {
                objectname
            } else {
                peeled
            };
            (name, RefKind::Tag, target)
        } else {
            continue;
        };
        refs.push(GitRef {
            name: name.to_string(),
            kind,
            target: Oid::new(target)?,
        });
    }
    Ok(refs)
}

/// Stash entries in reflog order (`stash@{0}` first).
pub fn stashes(ctx: &RepositoryContext) -> Result<Vec<GitStash>, GitError> {
    let out = GitCommand::read(&ctx.root, ["stash", "list", "--format=%gd%x1f%at%x1f%s"]).run()?;
    if out.truncated {
        return Err(GitError::Parse {
            what: "stashes",
            detail: "stash list output truncated".to_string(),
        });
    }
    let mut stashes = Vec::new();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        if line.is_empty() {
            continue;
        }
        let mut parts = line.splitn(3, '\x1f');
        let name = parts.next().unwrap_or("").to_string();
        let time = parts.next().unwrap_or("");
        let subject = parts.next().unwrap_or("").to_string();
        let author_time = time.parse::<i64>().map_err(|_| GitError::Parse {
            what: "stashes",
            detail: format!("invalid stash timestamp: {time:?}"),
        })?;
        stashes.push(GitStash {
            name,
            author_time,
            subject,
        });
    }
    Ok(stashes)
}
