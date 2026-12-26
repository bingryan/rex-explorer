//! Add gitignore rules for a repository-relative path.
//!
//! The caller builds the rule from a [`RepoPath`] with [`ignore_pattern`] and
//! passes it here. Rules are appended to the root `.gitignore` or to the
//! repository's local exclude file (`git rev-parse --git-path
//! info/exclude`), keeping every other line and the file's mode intact.
//! Waits on the repository lock belong to the caller so the write runs under
//! the same lock as every other Git write.

use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use super::error::GitError;
use super::exec::{GitCommand, TIMEOUT_PROBE, TIMEOUT_QUERY};
use super::repo::{RepoPath, RepositoryContext};

/// Where a new ignore rule is written.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IgnoreTarget {
    /// The work tree's root `.gitignore`.
    RepoGitignore,
    /// The repository's local exclude file (`<git dir>/info/exclude`).
    InfoExclude,
}

impl IgnoreTarget {
    pub fn as_str(self) -> &'static str {
        match self {
            IgnoreTarget::RepoGitignore => "gitignore",
            IgnoreTarget::InfoExclude => "exclude",
        }
    }

    pub fn from_wire(value: &str) -> Option<Self> {
        match value {
            "gitignore" => Some(IgnoreTarget::RepoGitignore),
            "exclude" | "info_exclude" | "info-exclude" => Some(IgnoreTarget::InfoExclude),
            _ => None,
        }
    }
}

/// Which rule form to build from a path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IgnoreKind {
    /// The exact file (`/a/b.txt`).
    File,
    /// The exact directory (`/a/b/`).
    Folder,
    /// Every file with the same basename extension (`*.ext`).
    Extension,
}

impl IgnoreKind {
    pub fn as_str(self) -> &'static str {
        match self {
            IgnoreKind::File => "file",
            IgnoreKind::Folder => "folder",
            IgnoreKind::Extension => "extension",
        }
    }

    pub fn from_wire(value: &str) -> Option<Self> {
        match value {
            "file" => Some(IgnoreKind::File),
            "folder" | "dir" | "directory" => Some(IgnoreKind::Folder),
            "extension" | "ext" => Some(IgnoreKind::Extension),
            _ => None,
        }
    }
}

/// Outcome of [`add_ignore_rule`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddStatus {
    Added,
    AlreadyPresent,
}

/// What [`add_ignore_rule`] wrote and which tracked paths still match it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddOutcome {
    pub status: AddStatus,
    pub pattern: String,
    pub file: PathBuf,
    /// Tracked paths matched by the rule. They stay tracked until the user
    /// runs `git rm --cached`; this function never removes anything.
    pub tracked_paths: Vec<RepoPath>,
}

/// Build the gitignore pattern for `path` in the requested form. Returns
/// `None` for [`IgnoreKind::Extension`] when `path` has no basename extension.
///
/// Literal file/folder rules escape `* ? [ \`, a leading `#`/`!`, and
/// trailing spaces (`\#`, `\!`, `\ `) so names are matched literally instead
/// of being interpreted as wildcards, comments, or negations.
pub fn ignore_pattern(path: &RepoPath, kind: IgnoreKind) -> Option<String> {
    let raw = path.display_lossy();
    match kind {
        IgnoreKind::File => Some(format!("/{}", escape_literal(&raw, true, true))),
        IgnoreKind::Folder => Some(format!("/{}/", escape_literal(&raw, true, false))),
        IgnoreKind::Extension => {
            let extension = Path::new(&raw).extension()?.to_str()?;
            if extension.is_empty() {
                return None;
            }
            Some(format!("*.{}", escape_literal(extension, false, true)))
        }
    }
}

/// Escape one literal pattern fragment. `leading` escapes a leading `#`/`!`;
/// `trailing` escapes trailing spaces (a space is only special at the end of
/// the whole pattern).
fn escape_literal(text: &str, leading: bool, trailing: bool) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len() + 4);
    for (index, ch) in chars.iter().copied().enumerate() {
        let first = index == 0;
        let trailing_space =
            trailing && ch == ' ' && chars[index..].iter().all(|candidate| *candidate == ' ');
        let needs_escape = matches!(ch, '\\' | '*' | '?' | '[')
            || (leading && first && matches!(ch, '#' | '!'))
            || trailing_space;
        if needs_escape {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

/// Append `pattern` to the repository root `.gitignore` or the local
/// exclude file, atomically and without rewriting other lines.
///
/// The caller must hold the repository lock. A symlinked or non-regular
/// target is refused. When the exact pattern line is already present no file
/// write happens and [`AddStatus::AlreadyPresent`] is returned; `tracked_paths`
/// is still computed so the UI can warn that tracked files remain governed by
/// the rule until `git rm --cached`.
pub fn add_ignore_rule(
    repo: &RepositoryContext,
    target: IgnoreTarget,
    pattern: &str,
) -> Result<AddOutcome, GitError> {
    if pattern.is_empty() || pattern.contains(['\n', '\r']) {
        return Err(GitError::Failed {
            code: None,
            stderr: "invalid ignore pattern".to_string(),
        });
    }
    let file = match target {
        IgnoreTarget::RepoGitignore => repo.root.join(".gitignore"),
        IgnoreTarget::InfoExclude => info_exclude_path(repo)?,
    };
    let existing = match fs::symlink_metadata(&file) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(GitError::Failed {
                    code: None,
                    stderr: format!("refusing to write symlink: {}", file.display()),
                });
            }
            if !meta.file_type().is_file() {
                return Err(GitError::Failed {
                    code: None,
                    stderr: format!("not a regular file: {}", file.display()),
                });
            }
            Some(meta)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    let content = match &existing {
        Some(_) => fs::read(&file)?,
        None => Vec::new(),
    };
    let present = has_pattern_line(&content, pattern);
    if !present {
        let eol: &[u8] = if content.windows(2).any(|window| window == b"\r\n") {
            b"\r\n"
        } else {
            b"\n"
        };
        let mut updated = content;
        if !updated.is_empty() && !updated.ends_with(b"\n") {
            updated.extend_from_slice(eol);
        }
        updated.extend_from_slice(pattern.as_bytes());
        updated.extend_from_slice(eol);
        #[cfg(unix)]
        let mode = existing.as_ref().map(|meta| {
            use std::os::unix::fs::PermissionsExt;
            meta.permissions().mode() & 0o7777
        });
        #[cfg(not(unix))]
        let mode = None;
        write_atomic(&file, &updated, mode)?;
    }
    let tracked_paths = match tracked_paths_matching(repo, pattern) {
        Ok(paths) => paths,
        Err(error) => {
            eprintln!("rex-explorer: could not list tracked paths matching `{pattern}`: {error}");
            Vec::new()
        }
    };
    Ok(AddOutcome {
        status: if present {
            AddStatus::AlreadyPresent
        } else {
            AddStatus::Added
        },
        pattern: pattern.to_string(),
        file,
        tracked_paths,
    })
}

fn has_pattern_line(content: &[u8], pattern: &str) -> bool {
    content.split(|byte| *byte == b'\n').any(|line| {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        line == pattern.as_bytes()
    })
}

fn write_atomic(path: &Path, bytes: &[u8], mode: Option<u32>) -> Result<(), GitError> {
    let parent = path.parent().ok_or_else(|| GitError::Failed {
        code: None,
        stderr: format!("ignore file has no parent directory: {}", path.display()),
    })?;
    fs::create_dir_all(parent)?;
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let base = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("ignore");
    for _ in 0..32 {
        let sequence = COUNTER.fetch_add(1, Ordering::Relaxed);
        let temp = parent.join(format!(".{base}.tmp-{}-{sequence}", std::process::id()));
        let mut file = match OpenOptions::new().write(true).create_new(true).open(&temp) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.into()),
        };
        let write_result = (|| -> std::io::Result<()> {
            file.write_all(bytes)?;
            file.sync_all()?;
            #[cfg(unix)]
            if let Some(mode) = mode {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&temp, fs::Permissions::from_mode(mode))?;
            }
            #[cfg(not(unix))]
            let _ = mode;
            Ok(())
        })();
        drop(file);
        if let Err(error) = write_result {
            let _ = fs::remove_file(&temp);
            return Err(error.into());
        }
        if let Err(error) = fs::rename(&temp, path) {
            let _ = fs::remove_file(&temp);
            return Err(error.into());
        }
        return Ok(());
    }
    Err(GitError::Failed {
        code: None,
        stderr: format!(
            "could not create a temporary file next to {}",
            path.display()
        ),
    })
}

fn info_exclude_path(repo: &RepositoryContext) -> Result<PathBuf, GitError> {
    let out = GitCommand::read(&repo.root, ["rev-parse", "--git-path", "info/exclude"])
        .timeout(TIMEOUT_PROBE)
        .run()?;
    if out.truncated {
        return Err(GitError::Parse {
            what: "info/exclude path",
            detail: "rev-parse output truncated".to_string(),
        });
    }
    let raw = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if raw.is_empty() {
        return Err(GitError::Parse {
            what: "info/exclude path",
            detail: "empty rev-parse output".to_string(),
        });
    }
    let root = if repo.root.is_absolute() {
        repo.root.clone()
    } else {
        std::env::current_dir()?.join(&repo.root)
    };
    let candidate = Path::new(&raw);
    let joined = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        root.join(candidate)
    };
    Ok(normalize_path(&joined))
}

fn normalize_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn tracked_paths_matching(
    repo: &RepositoryContext,
    pattern: &str,
) -> Result<Vec<RepoPath>, GitError> {
    let mut args: Vec<OsString> = vec![
        OsString::from("--literal-pathspecs"),
        OsString::from("ls-files"),
        OsString::from("-z"),
        OsString::from("-c"),
        OsString::from("-i"),
        OsString::from(format!("--exclude={pattern}")),
    ];
    if let Some(scope) = pattern_scope(pattern) {
        args.push(OsString::from("--"));
        args.push(scope.into_os_string());
    }
    let out = GitCommand::read(&repo.root, args)
        .timeout(TIMEOUT_QUERY)
        .run()?;
    if out.truncated {
        return Err(GitError::Parse {
            what: "tracked ignore matches",
            detail: "ls-files output truncated".to_string(),
        });
    }
    let mut paths = Vec::new();
    for chunk in out.stdout.split(|byte| *byte == 0) {
        if chunk.is_empty() {
            continue;
        }
        let text = String::from_utf8_lossy(chunk);
        if let Ok(path) = RepoPath::new(text.as_ref()) {
            paths.push(path);
        }
    }
    Ok(paths)
}

/// Path scope for `git ls-files`: anchored patterns are already relative to
/// the repository root, so their literal path limits the search. Unanchored
/// extension patterns stay repository-wide.
fn pattern_scope(pattern: &str) -> Option<PathBuf> {
    let rest = pattern.strip_prefix('/')?;
    let rest = rest.strip_suffix('/').unwrap_or(rest);
    let mut chars = rest.chars();
    let mut literal = String::new();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            if let Some(escaped) = chars.next() {
                literal.push(escaped);
            }
        } else {
            literal.push(ch);
        }
    }
    let mut scope = PathBuf::new();
    for component in Path::new(&literal).components() {
        match component {
            Component::Normal(part) => scope.push(part),
            Component::CurDir => {}
            _ => return None,
        }
    }
    if scope.as_os_str().is_empty() {
        None
    } else {
        Some(scope)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn git(dir: &Path, args: &[&str]) -> std::process::Output {
        Command::new("git")
            .current_dir(dir)
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "-c",
                "init.defaultBranch=main",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .expect("git spawns")
    }

    fn git_ok(dir: &Path, args: &[&str]) {
        let out = git(dir, args);
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn test_repo() -> (tempfile::TempDir, RepositoryContext) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("repo");
        fs::create_dir_all(&root).unwrap();
        git_ok(&root, &["init", "-q", "-b", "main"]);
        git_ok(&root, &["config", "user.name", "Test"]);
        git_ok(&root, &["config", "user.email", "test@example.com"]);
        git_ok(&root, &["config", "commit.gpgsign", "false"]);
        fs::write(root.join("README.md"), "readme\n").unwrap();
        git_ok(&root, &["add", "README.md"]);
        git_ok(&root, &["commit", "-q", "-m", "init"]);
        let ctx = super::super::repo::discover(&root).unwrap();
        (tmp, ctx)
    }

    fn repo_path(text: &str) -> RepoPath {
        RepoPath::new(text).unwrap()
    }

    fn check_ignored(repo_root: &Path, path: &str) -> bool {
        // `check-ignore` rejects pathspec magic, including a leading `:` in a
        // literal file name; a `./` prefix keeps the name out of magic syntax.
        let prefixed;
        let path = if path.starts_with(':') {
            prefixed = format!("./{path}");
            prefixed.as_str()
        } else {
            path
        };
        git(repo_root, &["check-ignore", "--no-index", "-q", "--", path])
            .status
            .success()
    }

    #[test]
    fn pattern_forms_and_escaping() {
        assert_eq!(
            ignore_pattern(&repo_path("a/b.txt"), IgnoreKind::File).unwrap(),
            "/a/b.txt"
        );
        assert_eq!(
            ignore_pattern(&repo_path("a/b"), IgnoreKind::Folder).unwrap(),
            "/a/b/"
        );
        assert_eq!(
            ignore_pattern(&repo_path("a/b.tar.gz"), IgnoreKind::Extension).unwrap(),
            "*.gz"
        );
        assert!(ignore_pattern(&repo_path("Makefile"), IgnoreKind::Extension).is_none());
        assert!(ignore_pattern(&repo_path(".env"), IgnoreKind::Extension).is_none());
        // Wildcards, brackets, backslash, leading #/!, and trailing spaces.
        assert_eq!(
            ignore_pattern(&repo_path("a/[x]*?.txt"), IgnoreKind::File).unwrap(),
            "/a/\\[x]\\*\\?.txt"
        );
        assert_eq!(
            ignore_pattern(&repo_path("a\\b"), IgnoreKind::File).unwrap(),
            "/a\\\\b"
        );
        assert_eq!(
            ignore_pattern(&repo_path("#x"), IgnoreKind::File).unwrap(),
            "/\\#x"
        );
        assert_eq!(
            ignore_pattern(&repo_path("!x"), IgnoreKind::File).unwrap(),
            "/\\!x"
        );
        assert_eq!(
            ignore_pattern(&repo_path("a b "), IgnoreKind::File).unwrap(),
            "/a b\\ "
        );
        assert_eq!(
            ignore_pattern(&repo_path("dir "), IgnoreKind::Folder).unwrap(),
            "/dir /"
        );
    }

    #[test]
    fn added_rules_match_with_check_ignore() {
        let (tmp, ctx) = test_repo();
        let root = &ctx.root;
        for dir in ["a/b", "dir [x]"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        for file in [
            "a/b.txt",
            "#x",
            "!x",
            "a b ",
            "[x].txt",
            "dir [x]/inner.txt",
        ] {
            fs::write(root.join(file), "x\n").unwrap();
        }

        let file_pattern = ignore_pattern(&repo_path("a/b.txt"), IgnoreKind::File).unwrap();
        let out = add_ignore_rule(&ctx, IgnoreTarget::RepoGitignore, &file_pattern).unwrap();
        assert_eq!(out.status, AddStatus::Added);
        assert!(check_ignored(root, "a/b.txt"));

        let hash_pattern = ignore_pattern(&repo_path("#x"), IgnoreKind::File).unwrap();
        add_ignore_rule(&ctx, IgnoreTarget::RepoGitignore, &hash_pattern).unwrap();
        assert!(check_ignored(root, "#x"));

        let bang_pattern = ignore_pattern(&repo_path("!x"), IgnoreKind::File).unwrap();
        add_ignore_rule(&ctx, IgnoreTarget::RepoGitignore, &bang_pattern).unwrap();
        assert!(check_ignored(root, "!x"));

        let spaced_pattern = ignore_pattern(&repo_path("a b "), IgnoreKind::File).unwrap();
        add_ignore_rule(&ctx, IgnoreTarget::RepoGitignore, &spaced_pattern).unwrap();
        assert!(check_ignored(root, "a b "));

        let bracket_pattern = ignore_pattern(&repo_path("[x].txt"), IgnoreKind::File).unwrap();
        add_ignore_rule(&ctx, IgnoreTarget::RepoGitignore, &bracket_pattern).unwrap();
        assert!(check_ignored(root, "[x].txt"));

        let folder_pattern = ignore_pattern(&repo_path("dir [x]"), IgnoreKind::Folder).unwrap();
        add_ignore_rule(&ctx, IgnoreTarget::RepoGitignore, &folder_pattern).unwrap();
        assert!(check_ignored(root, "dir [x]/inner.txt"));

        let extension_pattern =
            ignore_pattern(&repo_path("a/b.txt"), IgnoreKind::Extension).unwrap();
        add_ignore_rule(&ctx, IgnoreTarget::RepoGitignore, &extension_pattern).unwrap();
        assert!(check_ignored(root, "a/b.txt"));
        assert!(check_ignored(root, "[x].txt"));
        drop(tmp);
    }

    #[test]
    fn dedupes_preserves_mode_and_missing_trailing_newline() {
        let (tmp, ctx) = test_repo();
        let root = &ctx.root;
        let gitignore = root.join(".gitignore");
        fs::write(&gitignore, "target\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&gitignore, fs::Permissions::from_mode(0o600)).unwrap();
        }
        // Existing file has no trailing newline: the new rule gets its own line.
        fs::write(&gitignore, "target").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&gitignore, fs::Permissions::from_mode(0o600)).unwrap();
        }
        let first = add_ignore_rule(&ctx, IgnoreTarget::RepoGitignore, "/a.txt").unwrap();
        assert_eq!(first.status, AddStatus::Added);
        assert_eq!(fs::read_to_string(&gitignore).unwrap(), "target\n/a.txt\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&gitignore).unwrap().permissions().mode() & 0o7777,
                0o600
            );
        }
        let again = add_ignore_rule(&ctx, IgnoreTarget::RepoGitignore, "/a.txt").unwrap();
        assert_eq!(again.status, AddStatus::AlreadyPresent);
        assert_eq!(fs::read_to_string(&gitignore).unwrap(), "target\n/a.txt\n");
        drop(tmp);
    }

    #[test]
    fn preserves_crlf_line_endings() {
        let (tmp, ctx) = test_repo();
        let gitignore = ctx.root.join(".gitignore");
        fs::write(&gitignore, "/one\r\n/two\r\n").unwrap();
        add_ignore_rule(&ctx, IgnoreTarget::RepoGitignore, "/three").unwrap();
        assert_eq!(
            fs::read(&gitignore).unwrap(),
            b"/one\r\n/two\r\n/three\r\n".to_vec()
        );
        // Already-present check works with CRLF too.
        let again = add_ignore_rule(&ctx, IgnoreTarget::RepoGitignore, "/two").unwrap();
        assert_eq!(again.status, AddStatus::AlreadyPresent);
        drop(tmp);
    }

    #[test]
    fn info_exclude_uses_common_dir_for_linked_worktree() {
        let (tmp, main) = test_repo();
        let worktree = tmp.path().join("wt");
        git_ok(
            &main.root,
            &[
                "worktree",
                "add",
                "-q",
                &worktree.display().to_string(),
                "-b",
                "other",
            ],
        );
        let linked = super::super::repo::discover(&worktree).unwrap();
        let pattern = ignore_pattern(&repo_path("secret.txt"), IgnoreKind::File).unwrap();
        let outcome = add_ignore_rule(&linked, IgnoreTarget::InfoExclude, &pattern).unwrap();
        assert_eq!(outcome.status, AddStatus::Added);
        let expected = main.root.join(".git/info/exclude");
        assert_eq!(outcome.file, expected);
        assert!(
            fs::read_to_string(&expected)
                .unwrap()
                .lines()
                .any(|line| line == pattern)
        );
        // The worktree's own `.git` file is untouched; check-ignore still sees it.
        assert!(worktree.join(".git").is_file());
        assert!(check_ignored(&worktree, "secret.txt"));
        drop(tmp);
    }

    #[test]
    fn refuses_symlinked_gitignore() {
        let (tmp, ctx) = test_repo();
        let real = tmp.path().join("real-ignore");
        fs::write(&real, "keep\n").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&real, ctx.root.join(".gitignore")).unwrap();
        #[cfg(not(unix))]
        {
            drop(tmp);
            return;
        }
        let error = add_ignore_rule(&ctx, IgnoreTarget::RepoGitignore, "/a.txt").unwrap_err();
        assert!(error.to_string().contains("symlink"), "{error}");
        assert_eq!(fs::read_to_string(&real).unwrap(), "keep\n");
        drop(tmp);
    }

    #[test]
    fn reports_tracked_paths_without_untracking_them() {
        let (tmp, ctx) = test_repo();
        let root = &ctx.root;
        fs::create_dir_all(root.join("dir")).unwrap();
        fs::write(root.join("a.txt"), "a\n").unwrap();
        fs::write(root.join("dir/b.txt"), "b\n").unwrap();
        git_ok(root, &["add", "a.txt", "dir/b.txt"]);
        git_ok(root, &["commit", "-q", "-m", "files"]);

        let file_rule = ignore_pattern(&repo_path("a.txt"), IgnoreKind::File).unwrap();
        let out = add_ignore_rule(&ctx, IgnoreTarget::RepoGitignore, &file_rule).unwrap();
        assert_eq!(out.tracked_paths, vec![repo_path("a.txt")]);

        let folder_rule = ignore_pattern(&repo_path("dir"), IgnoreKind::Folder).unwrap();
        let out = add_ignore_rule(&ctx, IgnoreTarget::RepoGitignore, &folder_rule).unwrap();
        assert_eq!(out.tracked_paths, vec![repo_path("dir/b.txt")]);

        let extension_rule =
            ignore_pattern(&repo_path("dir/b.txt"), IgnoreKind::Extension).unwrap();
        let out = add_ignore_rule(&ctx, IgnoreTarget::RepoGitignore, &extension_rule).unwrap();
        assert_eq!(out.tracked_paths.len(), 2);

        // Nothing was untracked by the write.
        let listed = git(root, &["ls-files"]);
        let text = String::from_utf8_lossy(&listed.stdout);
        assert!(text.lines().any(|line| line == "a.txt"));
        assert!(text.lines().any(|line| line == "dir/b.txt"));
        drop(tmp);
    }

    #[test]
    fn tracked_lookup_treats_pathspec_magic_names_literally() {
        let (tmp, ctx) = test_repo();
        let root = &ctx.root;
        for name in [":(bad)", ":!x"] {
            fs::write(root.join(name), "x\n").unwrap();
        }
        git_ok(root, &["--literal-pathspecs", "add", ":(bad)", ":!x"]);
        git_ok(root, &["commit", "-q", "-m", "magic names"]);

        for name in [":(bad)", ":!x"] {
            let pattern = ignore_pattern(&repo_path(name), IgnoreKind::File).unwrap();
            let out = add_ignore_rule(&ctx, IgnoreTarget::RepoGitignore, &pattern).unwrap();
            assert_eq!(out.status, AddStatus::Added);
            assert_eq!(out.tracked_paths, vec![repo_path(name)]);
            assert!(check_ignored(root, name), "{pattern} should match {name}");
        }
        drop(tmp);
    }

    #[test]
    fn write_succeeds_without_tracked_warning_when_lookup_fails() {
        let (tmp, ctx) = test_repo();
        let root = &ctx.root;
        let index = root.join(".git/index");
        fs::remove_file(&index).unwrap();
        fs::create_dir(&index).unwrap();

        let pattern = ignore_pattern(&repo_path("README.md"), IgnoreKind::File).unwrap();
        let out = add_ignore_rule(&ctx, IgnoreTarget::RepoGitignore, &pattern).unwrap();
        assert_eq!(out.status, AddStatus::Added);
        assert!(out.tracked_paths.is_empty());
        assert_eq!(
            fs::read_to_string(root.join(".gitignore")).unwrap(),
            "/README.md\n"
        );
        assert!(check_ignored(root, "README.md"));
        drop(tmp);
    }

    #[cfg(unix)]
    #[test]
    fn new_ignore_file_mode_follows_umask() {
        let exe = std::env::current_exe().unwrap();
        let status = Command::new("sh")
            .arg("-c")
            .arg("umask 077; exec \"$@\"")
            .arg("sh")
            .arg(exe)
            .args([
                "--exact",
                "git::ignore::tests::new_ignore_file_mode_helper",
                "--ignored",
                "--nocapture",
            ])
            .status()
            .unwrap();
        assert!(status.success(), "umask helper failed");
    }

    #[cfg(unix)]
    #[test]
    #[ignore]
    fn new_ignore_file_mode_helper() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join(".gitignore");
        write_atomic(&file, b"/a.txt\n", None).unwrap();
        let mode = fs::metadata(&file).unwrap().permissions().mode() & 0o7777;
        assert_eq!(mode, 0o666 & !0o077, "new file mode follows the umask");

        fs::set_permissions(&file, fs::Permissions::from_mode(0o640)).unwrap();
        write_atomic(&file, b"/b.txt\n", Some(0o640)).unwrap();
        let mode = fs::metadata(&file).unwrap().permissions().mode() & 0o7777;
        assert_eq!(mode, 0o640, "existing file mode is preserved");
    }
}
