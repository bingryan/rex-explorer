//! Commit log pages and commit detail (`show`).

use std::ffi::OsString;
use std::time::Duration;

use super::error::GitError;
use super::exec::{CancelToken, GitCommand, TIMEOUT_QUERY};
use super::refs::{GitRef, RefKind, refs};
use super::repo::{Oid, RepoPath, RepositoryContext};
use super::status::{
    ChangeKind, FileChange, Numstat, apply_stats, parse_numstat, repo_path_from_bytes,
};

pub(crate) const LOG_FORMAT: &str = "--format=%H%x00%P%x00%an%x00%ae%x00%at%x00%D%x00%s";
pub(crate) const LOG_FIELDS: usize = 7;
/// Filtered log pages (author/date/path/pickaxe) may scan history and get
/// more time than a plain page; cancellable from the workspace.
pub const FILTERED_LOG_TIMEOUT: Duration = Duration::from_secs(20);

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
    /// True when a path filter made Git simplify the history (default
    /// history simplification, `--full-history` off).
    pub simplified: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitDetail {
    pub commit: GitCommit,
    pub files: Vec<FileChange>,
}

/// Signature validity from `git log --format=%G?`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SignatureValidity {
    Good,
    Bad,
    Unknown,
    Expired,
    ExpiredKey,
    Revoked,
    CannotCheck,
    #[default]
    None,
}

/// Signature status of one commit, parsed from
/// `%G?%x00%GS%x00%GK%x00%GF`. Any verification failure degrades to
/// [`SignatureValidity::CannotCheck`] instead of an error.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SignatureStatus {
    pub validity: SignatureValidity,
    pub signer: Option<String>,
    pub key: Option<String>,
    pub fingerprint: Option<String>,
}

impl SignatureStatus {
    pub fn unavailable() -> Self {
        Self {
            validity: SignatureValidity::CannotCheck,
            ..Default::default()
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogQuery {
    pub all: bool,
    pub limit: usize,
    pub skip: usize,
    pub author: Option<String>,
    pub paths: Vec<RepoPath>,
    pub since: Option<String>,
    pub until: Option<String>,
    pub pickaxe: Option<String>,
}

impl Default for LogQuery {
    fn default() -> Self {
        Self {
            all: false,
            limit: 200,
            skip: 0,
            author: None,
            paths: Vec::new(),
            since: None,
            until: None,
            pickaxe: None,
        }
    }
}

impl LogQuery {
    pub fn has_filters(&self) -> bool {
        self.author.is_some()
            || !self.paths.is_empty()
            || self.since.is_some()
            || self.until.is_some()
            || self.pickaxe.is_some()
    }

    /// Whether a filter other than paths is active. Those filters can emit
    /// commits without rewriting their parents, so parents outside the
    /// loaded filtered set must be pruned before graph lane allocation.
    pub fn has_non_path_filters(&self) -> bool {
        self.author.is_some()
            || self.since.is_some()
            || self.until.is_some()
            || self.pickaxe.is_some()
    }
}

/// Drop parents that are not present in `commits` (the loaded filtered set).
pub fn prune_unloaded_parents(commits: &mut [GitCommit]) {
    let loaded: std::collections::HashSet<Oid> =
        commits.iter().map(|commit| commit.id.clone()).collect();
    for commit in commits {
        commit.parents.retain(|parent| loaded.contains(parent));
    }
}

/// Validate a `--since` / `--until` filter: an ISO date (`YYYY-MM-DD`) or a
/// relative `N days|weeks|months ago` expression. Anything else is rejected
/// before Git runs.
pub fn validate_filter_date(value: &str) -> Result<(), GitError> {
    let trimmed = value.trim();
    let invalid = || GitError::Parse {
        what: "log filter date",
        detail: format!("invalid date {value:?}: expected YYYY-MM-DD or N days|weeks|months ago"),
    };
    if trimmed.is_empty() {
        return Err(invalid());
    }
    if trimmed.len() == 10 {
        let bytes = trimmed.as_bytes();
        let digits = |range: std::ops::Range<usize>| bytes[range].iter().all(u8::is_ascii_digit);
        if bytes[4] == b'-'
            && bytes[7] == b'-'
            && digits(0..4)
            && digits(5..7)
            && digits(8..10)
            && chrono::NaiveDate::parse_from_str(trimmed, "%Y-%m-%d").is_ok()
        {
            return Ok(());
        }
    }
    let parts: Vec<&str> = trimmed.split_whitespace().collect();
    if parts.len() == 3
        && parts[2] == "ago"
        && !parts[0].is_empty()
        && parts[0].len() <= 4
        && parts[0].bytes().all(|byte| byte.is_ascii_digit())
        && matches!(
            parts[1],
            "day" | "days" | "week" | "weeks" | "month" | "months"
        )
    {
        return Ok(());
    }
    Err(invalid())
}

fn parse_error(what: &'static str, detail: impl Into<String>) -> GitError {
    GitError::Parse {
        what,
        detail: detail.into(),
    }
}

/// Expand an ISO date filter to the start or end of that day so Git does not
/// substitute a time of day. Relative expressions pass through unchanged.
fn filter_date_arg(value: &str, end_of_day: bool) -> String {
    let trimmed = value.trim();
    let is_iso_date = trimmed.len() == 10
        && trimmed.as_bytes()[4] == b'-'
        && trimmed.as_bytes()[7] == b'-'
        && trimmed.bytes().enumerate().all(|(index, byte)| {
            if index == 4 || index == 7 {
                byte == b'-'
            } else {
                byte.is_ascii_digit()
            }
        });
    if is_iso_date {
        let time = if end_of_day { "23:59:59" } else { "00:00:00" };
        format!("{trimmed} {time}")
    } else {
        trimmed.to_string()
    }
}

pub(crate) fn parse_record(fields: &[&[u8]]) -> Result<GitCommit, GitError> {
    if fields.len() != LOG_FIELDS {
        return Err(parse_error(
            "log",
            format!(
                "expected {LOG_FIELDS} fields in log record, got {}",
                fields.len()
            ),
        ));
    }
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    let id = Oid::new(&text(fields[0]))?;
    let mut parents = Vec::new();
    for parent in text(fields[1]).split_whitespace() {
        parents.push(Oid::new(parent)?);
    }
    let author_name = text(fields[2]);
    let author_email = text(fields[3]);
    let author_time_raw = text(fields[4]);
    let author_time = author_time_raw
        .parse::<i64>()
        .map_err(|_| parse_error("log", format!("invalid author time: {author_time_raw:?}")))?;
    let subject = text(fields[6]);
    Ok(GitCommit {
        id,
        parents,
        author_name,
        author_email: if author_email.is_empty() {
            None
        } else {
            Some(author_email)
        },
        author_time,
        subject,
        body: None,
    })
}

/// Parse NUL-terminated log/show records. Every record has exactly
/// [`LOG_FIELDS`] NUL-separated fields; anything else is a parse error.
pub(crate) fn parse_log_output(raw: &[u8]) -> Result<Vec<GitCommit>, GitError> {
    let mut fields: Vec<&[u8]> = raw.split(|b| *b == 0).collect();
    if fields.last().is_some_and(|field| field.is_empty()) {
        fields.pop();
    }
    if fields.is_empty() {
        return Ok(Vec::new());
    }
    if !fields.len().is_multiple_of(LOG_FIELDS) {
        return Err(parse_error(
            "log",
            format!(
                "expected records of {LOG_FIELDS} NUL-separated fields, got {} fields",
                fields.len()
            ),
        ));
    }
    fields
        .as_chunks::<LOG_FIELDS>()
        .0
        .iter()
        .map(|chunk| parse_record(chunk.as_slice()))
        .collect()
}

/// Load one page of commits in `--date-order` (children before parents).
pub fn log_page(ctx: &RepositoryContext, query: LogQuery) -> Result<CommitPage, GitError> {
    log_page_with_cancel(ctx, query, None)
}

/// [`log_page`] with an optional cooperative cancellation token. Filtered
/// pages use a longer query timeout; cancellation kills the process group.
pub fn log_page_with_cancel(
    ctx: &RepositoryContext,
    query: LogQuery,
    cancel: Option<CancelToken>,
) -> Result<CommitPage, GitError> {
    let all_refs = refs(ctx)?;
    let head = all_refs
        .iter()
        .find(|r| r.kind == RefKind::Head)
        .map(|r| r.target.clone());
    let simplified = !query.paths.is_empty();
    if head.is_none() && !query.all && matches!(ctx.head, super::repo::Head::Unborn(_)) {
        return Ok(CommitPage {
            commits: Vec::new(),
            refs: all_refs,
            head: None,
            has_more: false,
            simplified,
        });
    }
    for (name, value) in [
        ("author", query.author.as_deref()),
        ("since", query.since.as_deref()),
        ("until", query.until.as_deref()),
        ("pickaxe", query.pickaxe.as_deref()),
    ] {
        if value.is_some_and(str::is_empty) {
            return Err(parse_error("log filter", format!("{name} filter is empty")));
        }
        if matches!(name, "author" | "pickaxe")
            && value.is_some_and(|text| text.contains(['\n', '\r']))
        {
            return Err(parse_error(
                "log filter",
                format!("{name} filter must not contain newlines"),
            ));
        }
    }
    if let Some(since) = &query.since {
        validate_filter_date(since)?;
    }
    if let Some(until) = &query.until {
        validate_filter_date(until)?;
    }
    let fetch = query.limit.saturating_add(1);
    let mut args: Vec<OsString> = vec![
        "log".into(),
        "--no-show-signature".into(),
        "--date-order".into(),
        "-z".into(),
        LOG_FORMAT.into(),
        "-n".into(),
        fetch.to_string().into(),
    ];
    if query.skip > 0 {
        args.push("--skip".into());
        args.push(query.skip.to_string().into());
    }
    if query.all {
        args.push("--all".into());
    }
    if !query.paths.is_empty() {
        // With pathspec history simplification Git only honors rewritten
        // parents in `%P` when `--parents` is passed.
        args.push("--parents".into());
    }
    if let Some(author) = &query.author {
        args.push("--regexp-ignore-case".into());
        args.push("--fixed-strings".into());
        args.push(format!("--author={author}").into());
    }
    if let Some(since) = &query.since {
        args.push(format!("--since={}", filter_date_arg(since, false)).into());
    }
    if let Some(until) = &query.until {
        args.push(format!("--until={}", filter_date_arg(until, true)).into());
    }
    if let Some(pickaxe) = &query.pickaxe {
        // `-S` is literal; `--pickaxe-regex` is never passed.
        args.push(format!("-S{pickaxe}").into());
    }
    if !query.paths.is_empty() {
        args.push("--".into());
        for path in &query.paths {
            args.push(path.as_path().as_os_str().to_os_string());
        }
    }
    let timeout = if query.has_filters() {
        FILTERED_LOG_TIMEOUT
    } else {
        TIMEOUT_QUERY
    };
    let mut command = GitCommand::read(&ctx.root, args).timeout(timeout);
    if let Some(token) = cancel {
        command = command.cancel_token(token);
    }
    let out = command.run()?;
    if out.truncated {
        return Err(parse_error("log", "log output truncated"));
    }
    let mut commits = parse_log_output(&out.stdout)?;
    let has_more = commits.len() > query.limit;
    commits.truncate(query.limit);
    if query.has_non_path_filters() && !has_more && query.skip == 0 {
        // Author/date/pickaxe filters can leave parents outside the filtered
        // set, even alongside path rewriting. When this page is the whole
        // filtered history, drop them so the lane builder never waits on
        // commits that can never arrive. Paged loads keep raw parents until
        // the caller prunes against all loaded commits.
        prune_unloaded_parents(&mut commits);
    }
    Ok(CommitPage {
        commits,
        refs: all_refs,
        head,
        has_more,
        simplified,
    })
}

pub(crate) fn parse_name_status(raw: &[u8]) -> Result<Vec<FileChange>, GitError> {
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
            submodule: false,
            submodule_commit_changed: false,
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
    let diff_tree = |mode: &str| -> Vec<String> {
        let mut args: Vec<String> = vec![
            "diff-tree".into(),
            "-r".into(),
            "--no-commit-id".into(),
            "-M".into(),
            "-z".into(),
            mode.into(),
        ];
        if let Some(parent) = first_parent {
            args.push(parent.to_string());
            args.push(oid.to_string());
        } else {
            args.push("--root".into());
            args.push(oid.to_string());
        }
        args
    };
    let name_status = GitCommand::read(&ctx.root, diff_tree("--name-status")).run()?;
    let numstat = GitCommand::read(&ctx.root, diff_tree("--numstat")).run()?;
    if name_status.truncated || numstat.truncated {
        return Err(parse_error("show files", "output truncated"));
    }
    Ok((name_status.stdout, numstat.stdout))
}

/// Load one commit with its full body and changed files. Merge commits are
/// diffed against their first parent.
pub fn show(ctx: &RepositoryContext, oid: &Oid) -> Result<CommitDetail, GitError> {
    let commit_spec = format!("{}^{{commit}}", oid.as_str());
    let meta_out = GitCommand::read(
        &ctx.root,
        [
            "show",
            "--no-show-signature",
            "-s",
            "-z",
            LOG_FORMAT,
            commit_spec.as_str(),
        ],
    )
    .run()?;
    if meta_out.truncated {
        return Err(parse_error("show", "metadata output truncated"));
    }
    let mut commits = parse_log_output(&meta_out.stdout)?;
    let mut commit = commits
        .drain(..)
        .next()
        .ok_or_else(|| parse_error("show", "no commit metadata returned"))?;
    let body_out = GitCommand::read(
        &ctx.root,
        [
            "show",
            "--no-show-signature",
            "-s",
            "--format=%B",
            commit.id.as_str(),
        ],
    )
    .run()?;
    if body_out.truncated {
        return Err(parse_error("show", "body output truncated"));
    }
    commit.body = body_from_full_message(&String::from_utf8_lossy(&body_out.stdout));
    let first_parent = commit.parents.first().filter(|_| commit.parents.len() > 1);
    let (name_status, numstat) = run_show_files(ctx, &commit.id, first_parent)?;
    let mut files = parse_name_status(&name_status)?;
    let stats: Vec<Numstat> = parse_numstat(&numstat)?;
    apply_stats(&mut files, &stats);
    Ok(CommitDetail { commit, files })
}

fn non_empty_text(field: &str) -> Option<String> {
    (!field.is_empty()).then(|| field.to_string())
}

fn parse_signature_output(raw: &[u8]) -> SignatureStatus {
    let text = String::from_utf8_lossy(raw);
    let fields: Vec<&str> = text.split('\0').collect();
    if fields.len() != 5 {
        return SignatureStatus::unavailable();
    }
    let code = fields[0];
    let mut chars = code.chars();
    let validity = match (chars.next(), chars.next()) {
        (Some('G'), None) => SignatureValidity::Good,
        (Some('B'), None) => SignatureValidity::Bad,
        (Some('U'), None) => SignatureValidity::Unknown,
        (Some('X'), None) => SignatureValidity::Expired,
        (Some('Y'), None) => SignatureValidity::ExpiredKey,
        (Some('R'), None) => SignatureValidity::Revoked,
        (Some('E'), None) => SignatureValidity::CannotCheck,
        (Some('N'), None) => SignatureValidity::None,
        _ => return SignatureStatus::unavailable(),
    };
    if validity == SignatureValidity::Bad && fields[4].trim().is_empty() {
        // A bad signature without verifier output is a silent verifier
        // failure, not a verified bad signature.
        return SignatureStatus::unavailable();
    }
    SignatureStatus {
        validity,
        signer: non_empty_text(fields[1]),
        key: non_empty_text(fields[2]),
        fingerprint: non_empty_text(fields[3].trim_end_matches(['\n', '\r'])),
    }
}

/// Verify and read the signature of one commit. Missing gpg/ssh binaries,
/// non-zero git exits, timeouts, or malformed output all map to
/// [`SignatureValidity::CannotCheck`] — never an error.
pub fn signature(ctx: &RepositoryContext, oid: &Oid) -> SignatureStatus {
    let format = "--format=%G?%x00%GS%x00%GK%x00%GF%x00%GG";
    let Ok((code, out, stderr)) = GitCommand::read(
        &ctx.root,
        ["log", "--no-show-signature", "-1", format, oid.as_str()],
    )
    .timeout(TIMEOUT_QUERY)
    .run_unchecked() else {
        return SignatureStatus::unavailable();
    };
    if code != Some(0) || out.truncated {
        return SignatureStatus::unavailable();
    }
    let status = parse_signature_output(&out.stdout);
    if !stderr.trim().is_empty()
        || (status.validity == SignatureValidity::None && commit_has_signature_header(ctx, oid))
    {
        // Git reports a failed gpg/ssh invocation either on stderr or as
        // `%G?` = N while the commit still carries a signature header (for
        // example a verifier that exits non-zero). A genuinely unsigned
        // commit has neither a verifier error nor a signature header.
        return SignatureStatus::unavailable();
    }
    status
}

fn commit_has_signature_header(ctx: &RepositoryContext, oid: &Oid) -> bool {
    let Ok((code, out, _)) = GitCommand::read(&ctx.root, ["cat-file", "commit", oid.as_str()])
        .timeout(TIMEOUT_QUERY)
        .run_unchecked()
    else {
        return false;
    };
    if code != Some(0) || out.truncated {
        return false;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    for line in text.lines() {
        if line.is_empty() {
            break;
        }
        if line.starts_with("gpgsig ") || line.starts_with("gpgsig-sha256 ") {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod signature_tests {
    use super::*;

    fn fields(code: &str, signer: &str, key: &str, fingerprint: &str) -> Vec<u8> {
        format!("{code}\0{signer}\0{key}\0{fingerprint}\0\n").into_bytes()
    }

    fn output(code: &str, signer: &str, key: &str, fingerprint: &str, raw: &str) -> Vec<u8> {
        format!("{code}\0{signer}\0{key}\0{fingerprint}\0{raw}\n").into_bytes()
    }

    #[test]
    fn maps_every_git_validity_code() {
        let cases = [
            ("G", SignatureValidity::Good),
            ("U", SignatureValidity::Unknown),
            ("X", SignatureValidity::Expired),
            ("Y", SignatureValidity::ExpiredKey),
            ("R", SignatureValidity::Revoked),
            ("E", SignatureValidity::CannotCheck),
            ("N", SignatureValidity::None),
            ("?", SignatureValidity::CannotCheck),
        ];
        for (code, expected) in cases {
            let status = parse_signature_output(&fields(code, "", "", ""));
            assert_eq!(status.validity, expected, "code {code}");
        }
        let bad = parse_signature_output(&output("B", "", "", "", "BAD signature"));
        assert_eq!(bad.validity, SignatureValidity::Bad);
    }

    #[test]
    fn bad_signature_requires_verifier_output_and_code_is_one_char() {
        let silent = parse_signature_output(&output("B", "", "", "", ""));
        assert!(matches!(silent.validity, SignatureValidity::CannotCheck));
        assert!(silent.signer.is_none());
        let bad = parse_signature_output(&output("B", "", "", "", "BAD signature from KEY"));
        assert_eq!(bad.validity, SignatureValidity::Bad);
        for malformed in ["", "GG", "x", " G", "Good signature\nG"] {
            let status = parse_signature_output(&fields(malformed, "", "", ""));
            assert!(
                matches!(status.validity, SignatureValidity::CannotCheck),
                "malformed code {malformed:?} must be unavailable"
            );
            assert!(status.signer.is_none());
        }
    }

    #[test]
    fn parses_signer_key_fingerprint_and_malformed_output() {
        let status = parse_signature_output(&fields("G", "Alice", "KEY123", "FP456"));
        assert_eq!(status.validity, SignatureValidity::Good);
        assert_eq!(status.signer.as_deref(), Some("Alice"));
        assert_eq!(status.key.as_deref(), Some("KEY123"));
        assert_eq!(status.fingerprint.as_deref(), Some("FP456"));
        let unsigned = parse_signature_output(&fields("N", "", "", ""));
        assert_eq!(unsigned.validity, SignatureValidity::None);
        assert!(unsigned.signer.is_none());
        assert_eq!(
            parse_signature_output(b"garbage").validity,
            SignatureValidity::CannotCheck
        );
    }
}
