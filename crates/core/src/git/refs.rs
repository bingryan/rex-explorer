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
    pub sha: Oid,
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

/// Resolve nested tags that `for-each-ref` only peeled one level on older
/// Git versions. One batched `rev-parse` resolves every such tag in the same
/// refs query.
fn peel_nested_tags(ctx: &RepositoryContext, refs: &mut [GitRef], pending: &[(usize, String)]) {
    if pending.is_empty() {
        return;
    }
    let mut args: Vec<String> = vec!["rev-parse".to_string()];
    for (_, oid) in pending {
        // `^{}` peels through any number of nested tags to the underlying
        // object (the commit for every normal tag).
        args.push(format!("{oid}^{{}}"));
    }
    let Ok(out) = GitCommand::read(&ctx.root, &args)
        .timeout(TIMEOUT_PROBE)
        .run()
    else {
        return;
    };
    if out.truncated {
        return;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let lines: Vec<&str> = text.lines().collect();
    if lines.len() != pending.len() {
        return;
    }
    for ((index, _), line) in pending.iter().zip(lines) {
        if let Ok(oid) = Oid::new(line.trim()) {
            refs[*index].target = oid;
        }
    }
}

/// All refs: HEAD (when it resolves), local branches, remote branches (HEAD
/// symrefs skipped), and tags peeled to their target commit.
pub fn refs(ctx: &RepositoryContext) -> Result<Vec<GitRef>, GitError> {
    let out = GitCommand::read(
        &ctx.root,
        [
            "for-each-ref",
            "--format=%(refname)%1f%(objectname)%1f%(*objectname)%1f%(*objecttype)",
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
    let mut pending_peels: Vec<(usize, String)> = Vec::new();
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
        let peeled_type = parts.next().unwrap_or("");
        let mut needs_peel: Option<String> = None;
        let (name, kind, target) = if let Some(name) = refname.strip_prefix("refs/heads/") {
            (name, RefKind::LocalBranch, objectname.to_string())
        } else if let Some(name) = refname.strip_prefix("refs/remotes/") {
            if name.ends_with("/HEAD") {
                continue;
            }
            (name, RefKind::RemoteBranch, objectname.to_string())
        } else if let Some(name) = refname.strip_prefix("refs/tags/") {
            let target = if peeled.is_empty() {
                objectname.to_string()
            } else if peeled_type == "tag" {
                // A tag of a tag: `%(*objectname)` can stop at the inner
                // tag object; peel it the rest of the way to the commit in
                // one batch after the ref list is parsed.
                needs_peel = Some(peeled.to_string());
                peeled.to_string()
            } else {
                peeled.to_string()
            };
            (name, RefKind::Tag, target)
        } else {
            continue;
        };
        let index = refs.len();
        refs.push(GitRef {
            name: name.to_string(),
            kind,
            target: Oid::new(&target)?,
        });
        if let Some(peeled) = needs_peel {
            pending_peels.push((index, peeled));
        }
    }
    peel_nested_tags(ctx, &mut refs, &pending_peels);
    Ok(refs)
}

/// Stash entries in reflog order (`stash@{0}` first).
pub fn stashes(ctx: &RepositoryContext) -> Result<Vec<GitStash>, GitError> {
    let out = GitCommand::read(
        &ctx.root,
        [
            "stash",
            "list",
            "-z",
            "--no-show-signature",
            "--format=%gd%x00%H%x00%at%x00%s",
        ],
    )
    .run()?;
    if out.truncated {
        return Err(GitError::Parse {
            what: "stashes",
            detail: "stash list output truncated".to_string(),
        });
    }
    let mut fields: Vec<&[u8]> = out.stdout.split(|b| *b == 0).collect();
    if fields.last().is_some_and(|field| field.is_empty()) {
        fields.pop();
    }
    if fields.is_empty() {
        return Ok(Vec::new());
    }
    if !fields.len().is_multiple_of(4) {
        return Err(GitError::Parse {
            what: "stashes",
            detail: format!(
                "expected records of 4 NUL-separated fields, got {} fields",
                fields.len()
            ),
        });
    }
    let mut stashes = Vec::new();
    for record in fields.as_chunks::<4>().0 {
        let name = String::from_utf8_lossy(record[0]).into_owned();
        let sha = Oid::new(&String::from_utf8_lossy(record[1]))?;
        let time = String::from_utf8_lossy(record[2]).into_owned();
        let subject = String::from_utf8_lossy(record[3]).into_owned();
        let author_time = time.parse::<i64>().map_err(|_| GitError::Parse {
            what: "stashes",
            detail: format!("invalid stash timestamp: {time:?}"),
        })?;
        stashes.push(GitStash {
            name,
            sha,
            author_time,
            subject,
        });
    }
    Ok(stashes)
}
