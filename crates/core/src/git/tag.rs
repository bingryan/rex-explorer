//! Git tags: create, delete a local tag, push one tag, and read tag details.
//!
//! Tag names are validated with `git check-ref-format refs/tags/<name>` and
//! explicit refusals for empty names, leading `-`, and `@{`. Creation never
//! forces (`-f` is never passed) and refuses an existing ref. Annotated tag
//! messages go through stdin (`-F -`) so multi-line messages and long text
//! are never placed on the command line. No command prompts interactively;
//! `GPG_TTY` is removed so a signing passphrase prompt fails instead of
//! hanging.

use super::error::GitError;
use super::exec::{CancelToken, GitCommand, TIMEOUT_PROBE};
use super::repo::{Oid, RepositoryContext};
use super::sync::{self, SyncOptions};

/// Whether a tag is lightweight (points directly at a commit) or annotated
/// (a tag object with a tagger and message).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TagKind {
    Lightweight,
    Annotated,
}

impl TagKind {
    pub fn as_str(self) -> &'static str {
        match self {
            TagKind::Lightweight => "lightweight",
            TagKind::Annotated => "annotated",
        }
    }
}

/// Read-only facts for one local tag. Never queries remotes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TagDetails {
    pub name: String,
    pub kind: TagKind,
    /// Raw object id stored in `refs/tags/<name>` (the tag object for an
    /// annotated tag, the target commit for a lightweight tag).
    pub ref_oid: Oid,
    /// Commit the tag ultimately points at.
    pub target: Oid,
    /// Raw `tagger` header value for annotated tags (name, email, timestamp).
    pub tagger: Option<String>,
    /// Tag message for annotated tags, trailing newlines trimmed.
    pub message: Option<String>,
}

fn failed(message: impl Into<String>) -> GitError {
    GitError::Failed {
        code: None,
        stderr: message.into(),
    }
}

fn short(oid: &Oid) -> String {
    oid.as_str().chars().take(7).collect()
}

/// Validate a tag name with `git check-ref-format refs/tags/<name>`; names
/// that are empty, have surrounding spaces, start with `-`, or contain `@{`
/// are refused before asking Git.
pub fn validate_tag_name(ctx: &RepositoryContext, name: &str) -> Result<(), GitError> {
    if name.is_empty()
        || name.trim() != name
        || name.starts_with('-')
        || name.contains("@{")
        || name.chars().any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return Err(failed(format!("invalid tag name: {name:?}")));
    }
    let full = format!("refs/tags/{name}");
    match GitCommand::read(&ctx.root, ["check-ref-format", &full])
        .timeout(TIMEOUT_PROBE)
        .run()
    {
        Ok(_) => Ok(()),
        Err(GitError::Failed { .. }) => Err(failed(format!("invalid tag name: {name:?}"))),
        Err(err) => Err(err),
    }
}

fn resolve_commit(ctx: &RepositoryContext, rev: &str) -> Result<Option<Oid>, GitError> {
    let expression = format!("{rev}^{{commit}}");
    let (code, out, stderr) =
        GitCommand::read(&ctx.root, ["rev-parse", "--verify", "--quiet", &expression])
            .timeout(TIMEOUT_PROBE)
            .run_unchecked()?;
    match code {
        Some(0) => {
            if out.truncated {
                return Err(GitError::Parse {
                    what: "commit",
                    detail: format!("rev-parse output truncated for {rev}"),
                });
            }
            let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
            Oid::new(&text).map(Some)
        }
        Some(1) | Some(128) => Ok(None),
        _ => Err(GitError::Failed { code, stderr }),
    }
}

fn tag_ref_oid(ctx: &RepositoryContext, name: &str) -> Result<Option<Oid>, GitError> {
    let full = format!("refs/tags/{name}");
    let (code, out, stderr) =
        GitCommand::read(&ctx.root, ["rev-parse", "--verify", "--quiet", &full])
            .timeout(TIMEOUT_PROBE)
            .run_unchecked()?;
    match code {
        Some(0) => {
            if out.truncated {
                return Err(GitError::Parse {
                    what: "tag",
                    detail: format!("rev-parse output truncated for {full}"),
                });
            }
            let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
            Oid::new(&text).map(Some)
        }
        Some(1) | Some(128) => Ok(None),
        _ => Err(GitError::Failed { code, stderr }),
    }
}

fn tag_exists(ctx: &RepositoryContext, name: &str) -> Result<bool, GitError> {
    Ok(tag_ref_oid(ctx, name)?.is_some())
}

/// Create a lightweight tag (no message) or annotated tag (message present)
/// pointing at `target_sha`. Refuses invalid names and an existing
/// `refs/tags/<name>`; never forces. Respects the user's signing config, but
/// non-interactively: a needed passphrase prompt fails instead of hanging.
pub fn create_tag(
    ctx: &RepositoryContext,
    name: &str,
    target_sha: &Oid,
    message: Option<&str>,
) -> Result<(), GitError> {
    validate_tag_name(ctx, name)?;
    if tag_exists(ctx, name)? {
        return Err(failed(format!("tag {name} already exists")));
    }
    let target = resolve_commit(ctx, target_sha.as_str())?.ok_or_else(|| {
        failed(format!(
            "tag target does not resolve to a commit: {target_sha}"
        ))
    })?;
    let target = target.as_str().to_string();
    match message {
        Some(message) => {
            // `--cleanup=verbatim` writes the message unchanged, and a signing
            // trailer is appended right after it: end the message with exactly
            // one newline so the signature never lands on the last text line.
            let mut body = message.trim_end_matches('\n').as_bytes().to_vec();
            body.push(b'\n');
            GitCommand::write(
                &ctx.root,
                [
                    "tag",
                    "-a",
                    "--cleanup=verbatim",
                    "-F",
                    "-",
                    "--",
                    name,
                    &target,
                ],
            )
            .stdin(body)
            .env_remove("GPG_TTY")
            .run()?;
        }
        None => {
            if sync::config_bool(ctx, "tag.gpgSign") == Some(true) {
                return Err(failed(
                    "tag.gpgSign is on: enter a message to create a signed annotated tag",
                ));
            }
            GitCommand::write(&ctx.root, ["tag", "--", name, &target])
                .env_remove("GPG_TTY")
                .run()?;
        }
    }
    Ok(())
}

/// Delete a local tag after re-reading the raw `refs/tags/<name>` object id
/// under the caller's repository lock. Refuses when the raw ref moved away
/// from `expected_oid` (including a re-annotated tag at the same commit),
/// then deletes atomically with `git update-ref -d refs/tags/<name>
/// <expected-oid>`. Remote copies are never touched.
pub fn delete_local_tag(
    ctx: &RepositoryContext,
    name: &str,
    expected_oid: &Oid,
) -> Result<(), GitError> {
    validate_tag_name(ctx, name)?;
    let current = tag_ref_oid(ctx, name)?.ok_or_else(|| failed(format!("tag {name} not found")))?;
    if current != *expected_oid {
        return Err(failed(format!(
            "tag {name} now points to {} (expected {}) — confirm again",
            short(&current),
            short(expected_oid)
        )));
    }
    let full = format!("refs/tags/{name}");
    GitCommand::write(
        &ctx.root,
        ["update-ref", "-d", &full, expected_oid.as_str()],
    )
    .run()?;
    Ok(())
}

/// Push one local tag to `remote` through the cancellable network path.
/// Never forces, never uses `+` in the refspec, passes `--no-follow-tags`
/// so `push.followTags=true` cannot add other tags, and refuses a mirror
/// remote.
/// A rejected update surfaces Git's message with credentials stripped.
pub fn push_tag(
    ctx: &RepositoryContext,
    remote: &str,
    name: &str,
    cancel: Option<CancelToken>,
) -> Result<(), GitError> {
    validate_tag_name(ctx, name)?;
    if !tag_exists(ctx, name)? {
        return Err(failed(format!("tag {name} not found")));
    }
    let mut opts = SyncOptions::default();
    if let Some(cancel) = cancel {
        opts = opts.with_cancel(cancel);
    }
    sync::push_tag_ref(ctx, remote, name, &opts)
}

/// Full local detail for one tag: kind, target commit, tagger, and message.
/// Read-only; never contacts a remote.
pub fn tag_details(ctx: &RepositoryContext, name: &str) -> Result<TagDetails, GitError> {
    validate_tag_name(ctx, name)?;
    let oid = tag_ref_oid(ctx, name)?.ok_or_else(|| failed(format!("tag {name} not found")))?;
    let target = resolve_commit(ctx, &format!("refs/tags/{name}"))?
        .ok_or_else(|| failed(format!("tag {name} does not point to a commit")))?;
    let out = GitCommand::read(&ctx.root, ["cat-file", "-t", oid.as_str()])
        .timeout(TIMEOUT_PROBE)
        .run()?;
    if out.truncated {
        return Err(GitError::Parse {
            what: "tag type",
            detail: "cat-file -t output truncated".to_string(),
        });
    }
    let object_type = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if object_type != "tag" {
        return Ok(TagDetails {
            name: name.to_string(),
            kind: TagKind::Lightweight,
            ref_oid: oid,
            target,
            tagger: None,
            message: None,
        });
    }
    let out = GitCommand::read(&ctx.root, ["cat-file", "tag", oid.as_str()]).run()?;
    if out.truncated {
        return Err(GitError::Parse {
            what: "tag object",
            detail: "cat-file tag output truncated".to_string(),
        });
    }
    let raw = String::from_utf8_lossy(&out.stdout);
    let (headers, body) = match raw.split_once("\n\n") {
        Some((headers, body)) => (headers, Some(body)),
        None => (raw.as_ref(), None),
    };
    let tagger = headers
        .lines()
        .find_map(|line| line.strip_prefix("tagger "))
        .map(|value| value.trim().to_string());
    let message = body.map(|body| body.trim_end_matches('\n').to_string());
    Ok(TagDetails {
        name: name.to_string(),
        kind: TagKind::Annotated,
        ref_oid: oid,
        target,
        tagger,
        message,
    })
}
