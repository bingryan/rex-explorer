//! Commit log pages and commit detail (`show`).

use super::error::GitError;
use super::exec::GitCommand;
use super::refs::{GitRef, RefKind, refs};
use super::repo::{Oid, RepositoryContext};
use super::status::{
    ChangeKind, FileChange, Numstat, apply_stats, parse_numstat, repo_path_from_bytes,
};

const LOG_FORMAT: &str = "--format=%H%x1f%P%x1f%an%x1f%ae%x1f%at%x1f%D%x1f%s%x1e";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitCommit {
    pub id: Oid,
    pub parents: Vec<Oid>,
    pub author_name: String,
    pub author_email: Option<String>,
    pub author_time: i64,
    pub subject: String,
    pub body: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitPage {
    pub commits: Vec<GitCommit>,
    pub refs: Vec<GitRef>,
    pub head: Option<Oid>,
    pub has_more: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitDetail {
    pub commit: GitCommit,
    pub files: Vec<FileChange>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LogQuery {
    pub all: bool,
    pub limit: usize,
    pub skip: usize,
}

impl Default for LogQuery {
    fn default() -> Self {
        Self {
            all: false,
            limit: 200,
            skip: 0,
        }
    }
}

fn parse_error(what: &'static str, detail: impl Into<String>) -> GitError {
    GitError::Parse {
        what,
        detail: detail.into(),
    }
}

fn parse_record(record: &str) -> Result<GitCommit, GitError> {
    let mut fields = record.splitn(7, '\x1f');
    let id = fields.next().unwrap_or("");
    let parents = fields.next().unwrap_or("");
    let author_name = fields.next().unwrap_or("");
    let author_email = fields.next().unwrap_or("");
    let author_time = fields.next().unwrap_or("");
    let _decorations = fields.next().unwrap_or("");
    let subject = fields.next().unwrap_or("");
    if fields.next().is_some() {
        return Err(parse_error("log", "too many fields in log record"));
    }
    let id = Oid::new(id)?;
    let mut parent_oids = Vec::new();
    for parent in parents.split_whitespace() {
        parent_oids.push(Oid::new(parent)?);
    }
    let author_time = author_time
        .parse::<i64>()
        .map_err(|_| parse_error("log", format!("invalid author time: {author_time:?}")))?;
    Ok(GitCommit {
        id,
        parents: parent_oids,
        author_name: author_name.to_string(),
        author_email: if author_email.is_empty() {
            None
        } else {
            Some(author_email.to_string())
        },
        author_time,
        subject: subject.to_string(),
        body: None,
    })
}

fn parse_log_output(raw: &[u8]) -> Result<Vec<GitCommit>, GitError> {
    let text = String::from_utf8_lossy(raw);
    let mut commits = Vec::new();
    for chunk in text.split('\x1e') {
        let chunk = chunk.strip_prefix('\n').unwrap_or(chunk);
        let chunk = chunk.strip_suffix('\r').unwrap_or(chunk);
        if chunk.is_empty() {
            continue;
        }
        commits.push(parse_record(chunk)?);
    }
    Ok(commits)
}

/// Load one page of commits in `--date-order` (children before parents).
pub fn log_page(ctx: &RepositoryContext, query: LogQuery) -> Result<CommitPage, GitError> {
    let all_refs = refs(ctx)?;
    let head = all_refs
        .iter()
        .find(|r| r.kind == RefKind::Head)
        .map(|r| r.target.clone());
    if head.is_none() && !query.all && matches!(ctx.head, super::repo::Head::Unborn(_)) {
        return Ok(CommitPage {
            commits: Vec::new(),
            refs: all_refs,
            head: None,
            has_more: false,
        });
    }
    let fetch = query.limit.saturating_add(1);
    let mut args: Vec<String> = vec![
        "log".to_string(),
        "--date-order".to_string(),
        LOG_FORMAT.to_string(),
        "-n".to_string(),
        fetch.to_string(),
    ];
    if query.skip > 0 {
        args.push("--skip".to_string());
        args.push(query.skip.to_string());
    }
    if query.all {
        args.push("--all".to_string());
    }
    let out = GitCommand::read(&ctx.root, args).run()?;
    if out.truncated {
        return Err(parse_error("log", "log output truncated"));
    }
    let mut commits = parse_log_output(&out.stdout)?;
    let has_more = commits.len() > query.limit;
    commits.truncate(query.limit);
    Ok(CommitPage {
        commits,
        refs: all_refs,
        head,
        has_more,
    })
}

fn parse_name_status(raw: &[u8]) -> Result<Vec<FileChange>, GitError> {
    let tokens: Vec<&[u8]> = raw.split(|b| *b == 0).collect();
    let mut files = Vec::new();
    let mut i = 0;
    while i < tokens.len() {
        let token = tokens[i];
        i += 1;
        if token.is_empty() {
            continue;
        }
        let kind = match token[0] {
            b'A' => ChangeKind::Added,
            b'M' => ChangeKind::Modified,
            b'D' => ChangeKind::Deleted,
            b'R' => ChangeKind::Renamed,
            b'C' => ChangeKind::Copied,
            b'T' => ChangeKind::TypeChanged,
            other => {
                return Err(parse_error(
                    "show files",
                    format!("unknown name-status code {:?}", other as char),
                ));
            }
        };
        let (path, old_path) = if matches!(kind, ChangeKind::Renamed | ChangeKind::Copied) {
            let old = tokens.get(i).copied().unwrap_or(&[]);
            let new = tokens.get(i + 1).copied().unwrap_or(&[]);
            i += 2;
            (repo_path_from_bytes(new)?, Some(repo_path_from_bytes(old)?))
        } else {
            let path = tokens.get(i).copied().unwrap_or(&[]);
            i += 1;
            (repo_path_from_bytes(path)?, None)
        };
        files.push(FileChange {
            path,
            old_path,
            kind,
            additions: None,
            deletions: None,
            binary: false,
        });
    }
    Ok(files)
}

fn body_from_full_message(full: &str) -> Option<String> {
    let trimmed = full.trim_end_matches(['\n', '\r']);
    let (_, rest) = trimmed.split_once('\n')?;
    let body = rest.trim_start_matches(['\n', '\r']);
    let body = body.trim_end_matches(['\n', '\r']);
    if body.is_empty() {
        None
    } else {
        Some(body.to_string())
    }
}

fn run_show_files(
    ctx: &RepositoryContext,
    oid: &Oid,
    first_parent: Option<&Oid>,
) -> Result<(Vec<u8>, Vec<u8>), GitError> {
    let (name_status_args, numstat_args): (Vec<String>, Vec<String>) =
        if let Some(parent) = first_parent {
            (
                vec![
                    "diff".into(),
                    "--name-status".into(),
                    "-M".into(),
                    "-z".into(),
                    parent.to_string(),
                    oid.to_string(),
                ],
                vec![
                    "diff".into(),
                    "--numstat".into(),
                    "-M".into(),
                    "-z".into(),
                    parent.to_string(),
                    oid.to_string(),
                ],
            )
        } else {
            (
                vec![
                    "show".into(),
                    "--format=".into(),
                    "--name-status".into(),
                    "-M".into(),
                    "-z".into(),
                    oid.to_string(),
                ],
                vec![
                    "show".into(),
                    "--format=".into(),
                    "--numstat".into(),
                    "-M".into(),
                    "-z".into(),
                    oid.to_string(),
                ],
            )
        };
    let name_status = GitCommand::read(&ctx.root, name_status_args).run()?;
    let numstat = GitCommand::read(&ctx.root, numstat_args).run()?;
    if name_status.truncated || numstat.truncated {
        return Err(parse_error("show files", "output truncated"));
    }
    Ok((name_status.stdout, numstat.stdout))
}

/// Load one commit with its full body and changed files. Merge commits are
/// diffed against their first parent.
pub fn show(ctx: &RepositoryContext, oid: &Oid) -> Result<CommitDetail, GitError> {
    let meta_out = GitCommand::read(&ctx.root, ["show", "-s", LOG_FORMAT, oid.as_str()]).run()?;
    if meta_out.truncated {
        return Err(parse_error("show", "metadata output truncated"));
    }
    let mut commits = parse_log_output(&meta_out.stdout)?;
    let mut commit = commits
        .drain(..)
        .next()
        .ok_or_else(|| parse_error("show", "no commit metadata returned"))?;
    let body_out =
        GitCommand::read(&ctx.root, ["show", "-s", "--format=%B", oid.as_str()]).run()?;
    if body_out.truncated {
        return Err(parse_error("show", "body output truncated"));
    }
    commit.body = body_from_full_message(&String::from_utf8_lossy(&body_out.stdout));
    let first_parent = commit.parents.first().filter(|_| commit.parents.len() > 1);
    let (name_status, numstat) = run_show_files(ctx, oid, first_parent)?;
    let mut files = parse_name_status(&name_status)?;
    let stats: Vec<Numstat> = parse_numstat(&numstat)?;
    apply_stats(&mut files, &stats);
    Ok(CommitDetail { commit, files })
}
