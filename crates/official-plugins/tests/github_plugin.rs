//! GitHub plugin tests: fake `gh` via `REX_EXPLORER_GH_BIN`, covering repo
//! detection, list parsing, view grouping/badges, cache fallback, auth/missing
//! errors, and token redaction.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use chrono::{Duration as ChronoDuration, Utc};
use serde_json::{Value, json};

use rex_explorer_official_plugins::github;

static ENV_LOCK: Mutex<()> = Mutex::new(());

fn env_lock() -> MutexGuard<'static, ()> {
    ENV_LOCK.lock().unwrap_or_else(|error| error.into_inner())
}

struct EnvGuard {
    key: String,
    old: Option<String>,
}

impl EnvGuard {
    fn set(key: impl Into<String>, value: impl Into<String>) -> Self {
        let key = key.into();
        let old = std::env::var(&key).ok();
        // Test-only env mutation; callers hold ENV_LOCK.
        unsafe { std::env::set_var(&key, value.into()) };
        Self { key, old }
    }

    fn remove(key: impl Into<String>) -> Self {
        let key = key.into();
        let old = std::env::var(&key).ok();
        // Test-only env mutation; callers hold ENV_LOCK.
        unsafe { std::env::remove_var(&key) };
        Self { key, old }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        // SAFETY: the guard is used under ENV_LOCK.
        unsafe {
            match &self.old {
                Some(value) => std::env::set_var(&self.key, value),
                None => std::env::remove_var(&self.key),
            }
        }
    }
}

struct Fixture {
    _guards: Vec<EnvGuard>,
    _bin_dir: tempfile::TempDir,
    data_dir: tempfile::TempDir,
    log: PathBuf,
    repo_root: tempfile::TempDir,
}

fn write_fake_gh(dir: &Path) -> PathBuf {
    let path = dir.join("fake-gh");
    let script = r#"#!/bin/sh
printf '%s\n' "$*" >> "$FAKE_GH_LOG"
case "$1 $2" in
  "auth status")
    case "$*" in *gitlab.com*) exit 1 ;; esac
    if [ -n "${FAKE_GH_AUTH_EXIT:-}" ]; then exit "$FAKE_GH_AUTH_EXIT"; fi
    exit 0
    ;;
  "pr list")
    if [ -n "${FAKE_GH_PR_ERR:-}" ]; then printf '%s' "$FAKE_GH_PR_ERR" >&2; fi
    if [ -n "${FAKE_GH_PR_OUT:-}" ]; then printf '%s' "$FAKE_GH_PR_OUT"; fi
    if [ -n "${FAKE_GH_PR_EXIT:-}" ]; then exit "$FAKE_GH_PR_EXIT"; fi
    exit 0
    ;;
  "issue list")
    if [ -n "${FAKE_GH_ISSUE_ERR:-}" ]; then printf '%s' "$FAKE_GH_ISSUE_ERR" >&2; fi
    if [ -n "${FAKE_GH_ISSUE_OUT:-}" ]; then printf '%s' "$FAKE_GH_ISSUE_OUT"; fi
    if [ -n "${FAKE_GH_ISSUE_EXIT:-}" ]; then exit "$FAKE_GH_ISSUE_EXIT"; fi
    exit 0
    ;;
  "pr checkout")
    if [ -n "${FAKE_GH_CHECKOUT_ERR:-}" ]; then printf '%s' "$FAKE_GH_CHECKOUT_ERR" >&2; fi
    if [ -n "${FAKE_GH_CHECKOUT_EXIT:-}" ]; then exit "$FAKE_GH_CHECKOUT_EXIT"; fi
    exit 0
    ;;
esac
exit 0
"#;
    fs::write(&path, script).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = fs::metadata(&path).unwrap().permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(&path, permissions).unwrap();
    }
    path
}

fn fixture() -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let fake = write_fake_gh(tmp.path());
    let data_dir = tempfile::tempdir().unwrap();
    let repo_root = tempfile::tempdir().unwrap();
    let log = tmp.path().join("gh.log");
    let guards = vec![
        EnvGuard::set("REX_EXPLORER_GH_BIN", fake.to_string_lossy().to_string()),
        EnvGuard::set(
            "REX_EXPLORER_PLUGIN_DATA_DIR",
            data_dir.path().to_string_lossy().to_string(),
        ),
        EnvGuard::set("FAKE_GH_LOG", log.to_string_lossy().to_string()),
        EnvGuard::remove("FAKE_GH_AUTH_EXIT"),
        EnvGuard::remove("FAKE_GH_PR_OUT"),
        EnvGuard::remove("FAKE_GH_ISSUE_OUT"),
        EnvGuard::remove("FAKE_GH_PR_EXIT"),
        EnvGuard::remove("FAKE_GH_ISSUE_EXIT"),
        EnvGuard::remove("FAKE_GH_PR_ERR"),
        EnvGuard::remove("FAKE_GH_ISSUE_ERR"),
        EnvGuard::remove("FAKE_GH_CHECKOUT_EXIT"),
        EnvGuard::remove("FAKE_GH_CHECKOUT_ERR"),
    ];
    Fixture {
        _guards: guards,
        _bin_dir: tmp,
        data_dir,
        log,
        repo_root,
    }
}

fn remote(name: &str, url: &str) -> Value {
    json!({ "name": name, "url": url })
}

fn view_params(fixture: &Fixture, remotes: Vec<Value>) -> Value {
    json!({
        "view_id": "github",
        "context": {
            "cwd": fixture.repo_root.path().to_string_lossy(),
            "repo_root": fixture.repo_root.path().to_string_lossy(),
            "remotes": remotes,
        }
    })
}

fn github_origin(fixture: &Fixture) -> Value {
    view_params(
        fixture,
        vec![remote("origin", "https://github.com/owner/repo.git")],
    )
}

fn ago_rfc3339(hours: i64, days: i64) -> String {
    (Utc::now() - ChronoDuration::hours(hours) - ChronoDuration::days(days)).to_rfc3339()
}

fn pr_payload() -> String {
    json!([
        {
            "number": 1,
            "title": "Approved change",
            "author": { "login": "alice" },
            "headRefName": "feat/approved",
            "baseRefName": "main",
            "isDraft": false,
            "reviewDecision": "APPROVED",
            "statusCheckRollup": [
                { "conclusion": "SUCCESS", "status": "COMPLETED" },
                { "state": "SUCCESS" }
            ],
            "labels": [
                { "name": "a" }, { "name": "b" }, { "name": "c" }, { "name": "d" }
            ],
            "updatedAt": ago_rfc3339(3, 0),
            "url": "https://github.com/owner/repo/pull/1",
            "headRefOid": "abc123",
            "mergeable": "MERGEABLE"
        },
        {
            "number": 2,
            "title": "Draft with failing checks",
            "author": { "login": "bob" },
            "headRefName": "feat/draft",
            "baseRefName": "main",
            "isDraft": true,
            "reviewDecision": "REVIEW_REQUIRED",
            "statusCheckRollup": [
                { "conclusion": "SUCCESS", "status": "COMPLETED" },
                { "conclusion": "FAILURE", "status": "COMPLETED" }
            ],
            "labels": [],
            "updatedAt": ago_rfc3339(2, 0),
            "url": "https://github.com/owner/repo/pull/2",
            "headRefOid": "def456",
            "mergeable": "MERGEABLE"
        },
        {
            "number": 3,
            "title": "Changes requested with pending checks",
            "author": { "login": "carol" },
            "headRefName": "feat/changes",
            "baseRefName": "main",
            "isDraft": false,
            "reviewDecision": "CHANGES_REQUESTED",
            "statusCheckRollup": [
                { "conclusion": null, "status": "IN_PROGRESS" }
            ],
            "labels": [],
            "updatedAt": ago_rfc3339(1, 0),
            "url": "https://github.com/owner/repo/pull/3",
            "headRefOid": "ghi789",
            "mergeable": "CONFLICTING"
        },
        {
            "number": 4,
            "title": "Needs review",
            "author": { "login": "dave" },
            "headRefName": "feat/review",
            "baseRefName": "main",
            "isDraft": false,
            "reviewDecision": "",
            "statusCheckRollup": [],
            "labels": [],
            "updatedAt": ago_rfc3339(0, 0),
            "url": "https://github.com/owner/repo/pull/4",
            "headRefOid": "jkl012",
            "mergeable": "MERGEABLE"
        }
    ])
    .to_string()
}

fn issue_payload() -> String {
    json!([
        {
            "number": 10,
            "title": "Issue with labels",
            "author": { "login": "erin" },
            "labels": [{ "name": "bug" }],
            "assignees": [],
            "updatedAt": ago_rfc3339(0, 2),
            "url": "https://github.com/owner/repo/issues/10",
            "comments": [{ "body": "a" }, { "body": "b" }, { "body": "c" }]
        }
    ])
    .to_string()
}

fn row_by_id<'a>(view: &'a Value, id: &str) -> &'a Value {
    view["groups"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|group| group["rows"].as_array().unwrap())
        .find(|row| row["id"] == id)
        .unwrap_or_else(|| panic!("row {id} missing from {view}"))
}

fn badge_texts(row: &Value) -> Vec<&str> {
    row["badges"]
        .as_array()
        .unwrap()
        .iter()
        .map(|badge| badge["text"].as_str().unwrap())
        .collect()
}

#[test]
fn view_groups_prs_and_builds_badges_and_subtitles() {
    let _lock = env_lock();
    let fixture = fixture();
    let _pr = EnvGuard::set("FAKE_GH_PR_OUT", pr_payload());
    let _issue = EnvGuard::set("FAKE_GH_ISSUE_OUT", issue_payload());

    let view = github::view("github", &github_origin(&fixture)).unwrap();
    assert_eq!(view["id"], "github");
    assert_eq!(view["title"], "GitHub");
    let toolbar: Vec<&str> = view["toolbar"]
        .as_array()
        .unwrap()
        .iter()
        .map(|action| action["id"].as_str().unwrap())
        .collect();
    assert_eq!(toolbar, ["mode", "mine", "refresh"]);
    assert_eq!(view["toolbar"][0]["label"], "Pull requests");
    let group_titles: Vec<&str> = view["groups"]
        .as_array()
        .unwrap()
        .iter()
        .map(|group| group["title"].as_str().unwrap())
        .collect();
    assert_eq!(
        group_titles,
        ["Needs review", "Changes requested", "Approved", "Draft"]
    );

    let needs_review = row_by_id(&view, "pr-4");
    assert_eq!(needs_review["title"], "#4 Needs review");
    assert!(badge_texts(needs_review).is_empty());

    let changes = row_by_id(&view, "pr-3");
    let subtitle = changes["subtitle"].as_str().unwrap();
    assert!(
        subtitle.contains("carol · feat/changes → main · "),
        "{subtitle}"
    );
    assert!(badge_texts(changes).contains(&"Changes requested"));
    assert!(badge_texts(changes).contains(&"Checks pending"));
    assert!(badge_texts(changes).contains(&"Conflicts"));
    let actions = changes["actions"].as_array().unwrap();
    assert_eq!(actions[0]["id"], "open");
    assert_eq!(actions[0]["key"], "o");
    assert_eq!(actions[1]["id"], "checkout");
    assert_eq!(actions[1]["key"], "c");
    assert_eq!(
        actions[1]["confirm"]["title"],
        "Check out PR #3 (`feat/changes`) in owner/repo?"
    );

    let approved = row_by_id(&view, "pr-1");
    assert!(badge_texts(approved).contains(&"Approved"));
    assert!(badge_texts(approved).contains(&"Checks passed"));
    let labels = badge_texts(approved);
    assert!(labels.contains(&"a"));
    assert!(labels.contains(&"+1"), "labels: {labels:?}");
    let approved_subtitle = approved["subtitle"].as_str().unwrap();
    assert!(approved_subtitle.starts_with("alice · feat/approved → main · "));
    assert!(approved_subtitle.ends_with('h'), "{approved_subtitle}");

    let draft = row_by_id(&view, "pr-2");
    assert!(badge_texts(draft).contains(&"Draft"));
    assert!(badge_texts(draft).contains(&"Checks failed"));

    let log = fs::read_to_string(&fixture.log).unwrap();
    assert!(
        log.contains("pr list --state open --limit 50"),
        "gh args: {log}"
    );
    assert!(
        log.contains("--repo github.com/owner/repo"),
        "gh args: {log}"
    );
    assert!(
        log.contains("statusCheckRollup")
            && log.contains("headRefOid")
            && log.contains("mergeable"),
        "gh args: {log}"
    );
}

#[test]
fn view_issues_mode_and_mine_toggle_args() {
    let _lock = env_lock();
    let fixture = fixture();
    let _pr = EnvGuard::set("FAKE_GH_PR_OUT", pr_payload());
    let _issue = EnvGuard::set("FAKE_GH_ISSUE_OUT", issue_payload());
    let settings = fixture.data_dir.path().join("settings.json");
    fs::write(
        &settings,
        json!({
            "github.com/owner/repo": { "mode": "issues", "mine": true }
        })
        .to_string(),
    )
    .unwrap();

    let view = github::view("github", &github_origin(&fixture)).unwrap();
    assert_eq!(view["toolbar"][0]["label"], "Issues");
    let groups = view["groups"].as_array().unwrap();
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0]["rows"][0]["id"], "issue-10");
    let row = &groups[0]["rows"][0];
    assert_eq!(row["title"], "#10 Issue with labels");
    let subtitle = row["subtitle"].as_str().unwrap();
    assert!(subtitle.starts_with("erin · 3 comments · "), "{subtitle}");
    assert!(subtitle.ends_with('d'), "{subtitle}");
    assert_eq!(badge_texts(row), ["bug"]);
    let actions = row["actions"].as_array().unwrap();
    assert_eq!(actions.len(), 1);
    assert_eq!(actions[0]["id"], "open");

    let log = fs::read_to_string(&fixture.log).unwrap();
    assert!(log.contains("pr list"), "{log}");
    assert!(log.contains("--author @me"), "mine PR args: {log}");
    assert!(log.contains("issue list"), "{log}");
    assert!(log.contains("--assignee @me"), "mine issue args: {log}");
    assert!(log.contains("--repo github.com/owner/repo"), "{log}");
}

#[test]
fn view_handles_missing_gh_auth_failure_and_non_github_remotes() {
    let _lock = env_lock();
    let fixture = fixture();

    // Non-GitHub remote (no gh call needed).
    let gitlab = view_params(
        &fixture,
        vec![remote("origin", "https://gitlab.com/owner/repo.git")],
    );
    let view = github::view("github", &gitlab).unwrap();
    assert_eq!(view["empty_text"], "Not a GitHub repository");

    // No context repo at all.
    let none = github::view("github", &json!({ "view_id": "github", "context": {} })).unwrap();
    assert_eq!(none["empty_text"], "Open a terminal in a GitHub repository");

    // Auth failure.
    let _auth = EnvGuard::set("FAKE_GH_AUTH_EXIT", "1");
    let view = github::view("github", &github_origin(&fixture)).unwrap();
    assert_eq!(view["empty_text"], "Run `gh auth login`");
    drop(_auth);

    // Missing gh binary.
    let _missing = EnvGuard::set("REX_EXPLORER_GH_BIN", "/definitely/not/gh");
    let view = github::view("github", &github_origin(&fixture)).unwrap();
    assert_eq!(
        view["empty_text"],
        "Install the GitHub CLI: https://cli.github.com"
    );
    let toolbar_ids: Vec<&str> = view["toolbar"]
        .as_array()
        .unwrap()
        .iter()
        .map(|action| action["id"].as_str().unwrap())
        .collect();
    assert!(toolbar_ids.contains(&"open_install"), "{toolbar_ids:?}");
    let open = view["toolbar"]
        .as_array()
        .unwrap()
        .iter()
        .find(|action| action["id"] == "open_install")
        .unwrap();
    assert_eq!(open["label"], "Open");
}

#[test]
fn view_accepts_github_enterprise_host_known_to_gh() {
    let _lock = env_lock();
    let fixture = fixture();
    let _pr = EnvGuard::set("FAKE_GH_PR_OUT", "[]");
    let _issue = EnvGuard::set("FAKE_GH_ISSUE_OUT", "[]");
    let params = view_params(
        &fixture,
        vec![remote("origin", "git@ghe.example.com:org/tool.git")],
    );
    let view = github::view("github", &params).unwrap();
    assert_eq!(view["empty_text"], "No pull requests");
    let log = fs::read_to_string(&fixture.log).unwrap();
    assert!(
        log.contains("auth status --hostname ghe.example.com"),
        "{log}"
    );
    assert!(log.contains("--repo ghe.example.com/org/tool"), "{log}");
}

#[test]
fn view_falls_back_to_cache_with_error_text_and_redacts_tokens() {
    let _lock = env_lock();
    let fixture = fixture();
    let _pr = EnvGuard::set("FAKE_GH_PR_OUT", pr_payload());
    let _issue = EnvGuard::set("FAKE_GH_ISSUE_OUT", issue_payload());
    let first = github::view("github", &github_origin(&fixture)).unwrap();
    assert_eq!(row_by_id(&first, "pr-1")["title"], "#1 Approved change");

    // Both list calls now fail with token-bearing stderr.
    let _pr_out = EnvGuard::remove("FAKE_GH_PR_OUT");
    let _issue_out = EnvGuard::remove("FAKE_GH_ISSUE_OUT");
    let _pr_err = EnvGuard::set(
        "FAKE_GH_PR_ERR",
        "HTTP 403: API rate limit exceeded token=ghp_SECRET123",
    );
    let _issue_err = EnvGuard::set("FAKE_GH_ISSUE_ERR", "network error github_pat_abc_DEF999");
    let _pr_exit = EnvGuard::set("FAKE_GH_PR_EXIT", "1");
    let _issue_exit = EnvGuard::set("FAKE_GH_ISSUE_EXIT", "1");

    let fallback = github::view("github", &github_origin(&fixture)).unwrap();
    let title = row_by_id(&fallback, "pr-1")["title"].as_str().unwrap();
    assert_eq!(title, "#1 Approved change", "cached rows survive failure");
    let error = fallback["error_text"].as_str().unwrap();
    assert!(error.contains("rate limit"), "{error}");
    assert!(error.contains("[redacted]"), "{error}");
    assert!(!error.contains("ghp_SECRET123"), "{error}");
    assert!(!error.contains("github_pat_abc_DEF999"), "{error}");
}

#[test]
fn view_fetch_failure_without_cache_returns_error_text() {
    let _lock = env_lock();
    let fixture = fixture();
    let _pr_exit = EnvGuard::set("FAKE_GH_PR_EXIT", "1");
    let _issue_exit = EnvGuard::set("FAKE_GH_ISSUE_EXIT", "1");
    let _pr_err = EnvGuard::set("FAKE_GH_PR_ERR", "HTTP 403 rate limit");
    let _issue_err = EnvGuard::set("FAKE_GH_ISSUE_ERR", "network down");
    let view = github::view("github", &github_origin(&fixture)).unwrap();
    assert!(view["groups"].as_array().unwrap().is_empty());
    let error = view["error_text"].as_str().unwrap();
    assert!(error.contains("rate limit"), "{error}");
    assert!(error.contains("network down"), "{error}");
}

#[test]
fn upstream_remote_is_preferred_over_origin() {
    let _lock = env_lock();
    let fixture = fixture();
    let _pr = EnvGuard::set("FAKE_GH_PR_OUT", "[]");
    let _issue = EnvGuard::set("FAKE_GH_ISSUE_OUT", "[]");
    let params = view_params(
        &fixture,
        vec![
            remote("origin", "https://github.com/me/repo.git"),
            remote("upstream", "https://github.com/org/repo.git"),
        ],
    );
    github::view("github", &params).unwrap();
    let log = fs::read_to_string(&fixture.log).unwrap();
    assert!(log.contains("--repo github.com/org/repo"), "{log}");
    assert!(!log.contains("--repo github.com/me/repo"), "{log}");
}
