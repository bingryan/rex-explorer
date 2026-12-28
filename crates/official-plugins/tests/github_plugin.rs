//! GitHub plugin tests: fake `gh` via `REX_EXPLORER_GH_BIN`, covering repo
//! detection, list parsing, view grouping/badges, cache fallback, auth/missing
//! errors, and token redaction.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, MutexGuard};

use chrono::{Duration as ChronoDuration, Utc};
use rex_explorer_plugin_api::protocol::MAX_MESSAGE_BYTES;
use rex_explorer_plugin_api::view::{is_reserved_action_key, is_valid_view_id};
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
if [ -n "${FAKE_GH_ARGV_OUT:-}" ]; then
  : > "$FAKE_GH_ARGV_OUT"
  for arg in "$@"; do printf '%s\n' "$arg" >> "$FAKE_GH_ARGV_OUT"; done
fi
case "$1 $2" in
  "auth status")
    case "$*" in *gitlab.com*) exit 1 ;; esac
    if [ -n "${FAKE_GH_AUTH_EXIT:-}" ]; then exit "$FAKE_GH_AUTH_EXIT"; fi
    exit 0
    ;;
  "pr list")
    case "$*" in
      *"--state closed"*)
        if [ -n "${FAKE_GH_CLOSED_PR_ERR:-}" ]; then printf '%s' "$FAKE_GH_CLOSED_PR_ERR" >&2; fi
        if [ -n "${FAKE_GH_CLOSED_PR_OUT:-}" ]; then printf '%s' "$FAKE_GH_CLOSED_PR_OUT"; fi
        if [ -n "${FAKE_GH_CLOSED_PR_OUT_FILE:-}" ]; then cat "$FAKE_GH_CLOSED_PR_OUT_FILE"; fi
        if [ -n "${FAKE_GH_CLOSED_PR_EXIT:-}" ]; then exit "$FAKE_GH_CLOSED_PR_EXIT"; fi
        exit 0 ;;
    esac
    if [ -n "${FAKE_GH_PR_ERR:-}" ]; then printf '%s' "$FAKE_GH_PR_ERR" >&2; fi
    if [ -n "${FAKE_GH_PR_OUT:-}" ]; then printf '%s' "$FAKE_GH_PR_OUT"; fi
    if [ -n "${FAKE_GH_PR_OUT_FILE:-}" ]; then cat "$FAKE_GH_PR_OUT_FILE"; fi
    if [ -n "${FAKE_GH_PR_EXIT:-}" ]; then exit "$FAKE_GH_PR_EXIT"; fi
    exit 0
    ;;
  "issue list")
    case "$*" in
      *"--state closed"*)
        if [ -n "${FAKE_GH_CLOSED_ISSUE_ERR:-}" ]; then printf '%s' "$FAKE_GH_CLOSED_ISSUE_ERR" >&2; fi
        if [ -n "${FAKE_GH_CLOSED_ISSUE_OUT:-}" ]; then printf '%s' "$FAKE_GH_CLOSED_ISSUE_OUT"; fi
        if [ -n "${FAKE_GH_CLOSED_ISSUE_OUT_FILE:-}" ]; then cat "$FAKE_GH_CLOSED_ISSUE_OUT_FILE"; fi
        if [ -n "${FAKE_GH_CLOSED_ISSUE_EXIT:-}" ]; then exit "$FAKE_GH_CLOSED_ISSUE_EXIT"; fi
        exit 0 ;;
    esac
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
  "pr view"|"issue view")
    if [ -n "${FAKE_GH_VIEW_SLEEP:-}" ]; then sleep "$FAKE_GH_VIEW_SLEEP"; fi
    if [ -n "${FAKE_GH_VIEW_ERR:-}" ]; then printf '%s' "$FAKE_GH_VIEW_ERR" >&2; fi
    if [ -n "${FAKE_GH_VIEW_OUT:-}" ]; then printf '%s' "$FAKE_GH_VIEW_OUT"; fi
    if [ -n "${FAKE_GH_VIEW_EXIT:-}" ]; then exit "$FAKE_GH_VIEW_EXIT"; fi
    exit 0
    ;;
  "pr merge")
    if [ -n "${FAKE_GH_MERGE_ERR:-}" ]; then printf '%s' "$FAKE_GH_MERGE_ERR" >&2; fi
    if [ -n "${FAKE_GH_MERGE_EXIT:-}" ]; then exit "$FAKE_GH_MERGE_EXIT"; fi
    exit 0
    ;;
  "pr close"|"issue close")
    if [ -n "${FAKE_GH_CLOSE_ERR:-}" ]; then printf '%s' "$FAKE_GH_CLOSE_ERR" >&2; fi
    if [ -n "${FAKE_GH_CLOSE_EXIT:-}" ]; then exit "$FAKE_GH_CLOSE_EXIT"; fi
    exit 0
    ;;
  "pr reopen"|"issue reopen")
    if [ -n "${FAKE_GH_REOPEN_ERR:-}" ]; then printf '%s' "$FAKE_GH_REOPEN_ERR" >&2; fi
    if [ -n "${FAKE_GH_REOPEN_SLEEP:-}" ]; then sleep "$FAKE_GH_REOPEN_SLEEP"; fi
    if [ -n "${FAKE_GH_REOPEN_EXIT:-}" ]; then exit "$FAKE_GH_REOPEN_EXIT"; fi
    exit 0
    ;;
  "label list")
    if [ -n "${FAKE_GH_LABEL_SLEEP:-}" ]; then sleep "$FAKE_GH_LABEL_SLEEP"; fi
    if [ -n "${FAKE_GH_LABEL_ERR:-}" ]; then printf '%s' "$FAKE_GH_LABEL_ERR" >&2; fi
    if [ -n "${FAKE_GH_LABEL_OUT:-}" ]; then printf '%s' "$FAKE_GH_LABEL_OUT"; fi
    if [ -n "${FAKE_GH_LABEL_EXIT:-}" ]; then exit "$FAKE_GH_LABEL_EXIT"; fi
    exit 0
    ;;
  "api "*)
    case "$*" in
      *"/assignees?per_page=100"*)
        if [ -n "${FAKE_GH_ASSIGNEES_SLEEP:-}" ]; then sleep "$FAKE_GH_ASSIGNEES_SLEEP"; fi
        if [ -n "${FAKE_GH_ASSIGNEES_ERR:-}" ]; then printf '%s' "$FAKE_GH_ASSIGNEES_ERR" >&2; fi
        if [ -n "${FAKE_GH_ASSIGNEES_OUT:-}" ]; then printf '%s' "$FAKE_GH_ASSIGNEES_OUT"; fi
        if [ -n "${FAKE_GH_ASSIGNEES_EXIT:-}" ]; then exit "$FAKE_GH_ASSIGNEES_EXIT"; fi
        exit 0 ;;
      *"/milestones?state=all&per_page=100"*)
        if [ -n "${FAKE_GH_MILESTONES_SLEEP:-}" ]; then sleep "$FAKE_GH_MILESTONES_SLEEP"; fi
        if [ -n "${FAKE_GH_MILESTONES_ERR:-}" ]; then printf '%s' "$FAKE_GH_MILESTONES_ERR" >&2; fi
        if [ -n "${FAKE_GH_MILESTONES_OUT:-}" ]; then printf '%s' "$FAKE_GH_MILESTONES_OUT"; fi
        if [ -n "${FAKE_GH_MILESTONES_EXIT:-}" ]; then exit "$FAKE_GH_MILESTONES_EXIT"; fi
        exit 0 ;;
    esac
    exit 0
    ;;
  "pr edit"|"issue edit")
    if [ -n "${FAKE_GH_EDIT_ERR:-}" ]; then printf '%s' "$FAKE_GH_EDIT_ERR" >&2; fi
    if [ -n "${FAKE_GH_EDIT_EXIT:-}" ]; then exit "$FAKE_GH_EDIT_EXIT"; fi
    if [ -n "${FAKE_GH_REVIEW_ERR:-}" ]; then printf '%s' "$FAKE_GH_REVIEW_ERR" >&2; fi
    if [ -n "${FAKE_GH_REVIEW_EXIT:-}" ]; then exit "$FAKE_GH_REVIEW_EXIT"; fi
    exit 0
    ;;
  "pr comment"|"issue comment")
    if [ -n "${FAKE_GH_COMMENT_ERR:-}" ]; then printf '%s' "$FAKE_GH_COMMENT_ERR" >&2; fi
    if [ -n "${FAKE_GH_COMMENT_SLEEP:-}" ]; then sleep "$FAKE_GH_COMMENT_SLEEP"; fi
    prev=""
    for arg in "$@"; do
      if [ "$prev" = "--body-file" ] && [ -n "${FAKE_GH_COMMENT_BODY_OUT:-}" ]; then
        cp "$arg" "$FAKE_GH_COMMENT_BODY_OUT"
        if [ -n "${FAKE_GH_COMMENT_MODE_OUT:-}" ]; then
          if stat -f '%Lp' "$arg" >/dev/null 2>&1; then
            stat -f '%Lp' "$arg" > "$FAKE_GH_COMMENT_MODE_OUT"
          else
            stat -c '%a' "$arg" > "$FAKE_GH_COMMENT_MODE_OUT"
          fi
        fi
      fi
      prev="$arg"
    done
    if [ -n "${FAKE_GH_COMMENT_EXIT:-}" ]; then exit "$FAKE_GH_COMMENT_EXIT"; fi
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
        EnvGuard::remove("FAKE_GH_VIEW_OUT"),
        EnvGuard::remove("FAKE_GH_VIEW_ERR"),
        EnvGuard::remove("FAKE_GH_VIEW_EXIT"),
        EnvGuard::remove("FAKE_GH_VIEW_SLEEP"),
        EnvGuard::remove("FAKE_GH_MERGE_EXIT"),
        EnvGuard::remove("FAKE_GH_MERGE_ERR"),
        EnvGuard::remove("FAKE_GH_CLOSE_EXIT"),
        EnvGuard::remove("FAKE_GH_CLOSE_ERR"),
        EnvGuard::remove("FAKE_GH_CLOSED_PR_OUT"),
        EnvGuard::remove("FAKE_GH_CLOSED_ISSUE_OUT"),
        EnvGuard::remove("FAKE_GH_CLOSED_PR_ERR"),
        EnvGuard::remove("FAKE_GH_CLOSED_ISSUE_ERR"),
        EnvGuard::remove("FAKE_GH_CLOSED_PR_EXIT"),
        EnvGuard::remove("FAKE_GH_CLOSED_ISSUE_EXIT"),
        EnvGuard::remove("FAKE_GH_REOPEN_ERR"),
        EnvGuard::remove("FAKE_GH_REOPEN_EXIT"),
        EnvGuard::remove("FAKE_GH_REOPEN_SLEEP"),
        EnvGuard::remove("FAKE_GH_COMMENT_ERR"),
        EnvGuard::remove("FAKE_GH_COMMENT_EXIT"),
        EnvGuard::remove("FAKE_GH_COMMENT_SLEEP"),
        EnvGuard::remove("FAKE_GH_COMMENT_BODY_OUT"),
        EnvGuard::remove("FAKE_GH_COMMENT_MODE_OUT"),
        EnvGuard::remove("FAKE_GH_REVIEW_ERR"),
        EnvGuard::remove("FAKE_GH_REVIEW_EXIT"),
        EnvGuard::remove("FAKE_GH_LABEL_OUT"),
        EnvGuard::remove("FAKE_GH_LABEL_ERR"),
        EnvGuard::remove("FAKE_GH_LABEL_EXIT"),
        EnvGuard::remove("FAKE_GH_LABEL_SLEEP"),
        EnvGuard::remove("FAKE_GH_ASSIGNEES_OUT"),
        EnvGuard::remove("FAKE_GH_ASSIGNEES_ERR"),
        EnvGuard::remove("FAKE_GH_ASSIGNEES_EXIT"),
        EnvGuard::remove("FAKE_GH_ASSIGNEES_SLEEP"),
        EnvGuard::remove("FAKE_GH_MILESTONES_OUT"),
        EnvGuard::remove("FAKE_GH_MILESTONES_ERR"),
        EnvGuard::remove("FAKE_GH_MILESTONES_EXIT"),
        EnvGuard::remove("FAKE_GH_MILESTONES_SLEEP"),
        EnvGuard::remove("FAKE_GH_EDIT_ERR"),
        EnvGuard::remove("FAKE_GH_EDIT_EXIT"),
        EnvGuard::remove("FAKE_GH_ARGV_OUT"),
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
/// Writes a payload to a temp file and points a fake-gh `_FILE` env var at it.
/// Large payloads must not go through argv/env: Linux caps one env string at
/// 128 KiB (MAX_ARG_STRLEN), which makes spawning fake gh fail with E2BIG.
fn payload_file_env(
    fixture: &Fixture,
    env_name: &str,
    file_name: &str,
    value: impl Into<String>,
) -> EnvGuard {
    let path = fixture.data_dir.path().join(file_name);
    fs::write(&path, value.into()).unwrap();
    EnvGuard::set(env_name, path.to_string_lossy().to_string())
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

fn repo_key(repo_name: &str) -> String {
    github::repo_key(&github::Repo {
        host: "github.com".into(),
        owner: "owner".into(),
        name: repo_name.into(),
    })
}

fn cache_file_names(fixture: &Fixture) -> Vec<String> {
    let cache_dir = fixture.data_dir.path().join("cache");
    let mut names: Vec<String> = fs::read_dir(&cache_dir)
        .unwrap()
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// Candidate lists survive item mutations; only rows and labels are dropped.
fn surviving_list_caches() -> [String; 2] {
    [
        format!("{}-assignees.json", repo_key("repo")),
        format!("{}-milestones.json", repo_key("repo")),
    ]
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

fn single_pr_with_people(
    number: u64,
    labels: &[&str],
    assignees: &[&str],
    milestone: Option<&str>,
) -> String {
    let labels: Vec<Value> = labels.iter().map(|name| json!({ "name": name })).collect();
    let assignees: Vec<Value> = assignees
        .iter()
        .map(|login| json!({ "login": login }))
        .collect();
    let milestone = match milestone {
        Some(title) => json!({ "title": title }),
        None => Value::Null,
    };
    json!([{
        "number": number,
        "title": "Single PR",
        "author": { "login": "bob" },
        "headRefName": "feat/branch",
        "baseRefName": "main",
        "isDraft": false,
        "reviewDecision": "",
        "statusCheckRollup": [],
        "labels": labels,
        "assignees": assignees,
        "milestone": milestone,
        "updatedAt": ago_rfc3339(2, 0),
        "url": format!("https://github.com/owner/repo/pull/{number}"),
        "headRefOid": "abc123",
        "mergeable": "MERGEABLE"
    }])
    .to_string()
}

fn single_pr_payload(number: u64, labels: &[&str]) -> String {
    single_pr_with_people(number, labels, &[], None)
}

fn single_issue_with_people(
    number: u64,
    labels: &[&str],
    assignees: &[&str],
    milestone: Option<&str>,
) -> String {
    let labels: Vec<Value> = labels.iter().map(|name| json!({ "name": name })).collect();
    let assignees: Vec<Value> = assignees
        .iter()
        .map(|login| json!({ "login": login }))
        .collect();
    let milestone = match milestone {
        Some(title) => json!({ "title": title }),
        None => Value::Null,
    };
    json!([{
        "number": number,
        "title": "Single issue",
        "author": { "login": "erin" },
        "labels": labels,
        "assignees": assignees,
        "milestone": milestone,
        "updatedAt": ago_rfc3339(0, 2),
        "url": format!("https://github.com/owner/repo/issues/{number}")
    }])
    .to_string()
}

fn single_issue_payload(number: u64, labels: &[&str]) -> String {
    single_issue_with_people(number, labels, &[], None)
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
            "url": "https://github.com/owner/repo/issues/10"
        }
    ])
    .to_string()
}

fn closed_pr_payload() -> String {
    json!([
        {
            "number": 7,
            "title": "Closed fix",
            "author": { "login": "zoe" },
            "headRefName": "fix/closed",
            "baseRefName": "main",
            "isDraft": false,
            "reviewDecision": "",
            "statusCheckRollup": [],
            "labels": [],
            "updatedAt": ago_rfc3339(4, 0),
            "url": "https://github.com/owner/repo/pull/7",
            "headRefOid": "abc123",
            "mergeable": "UNKNOWN"
        }
    ])
    .to_string()
}

fn closed_issue_payload() -> String {
    json!([
        {
            "number": 11,
            "title": "Closed issue",
            "author": { "login": "yan" },
            "labels": [],
            "assignees": [],
            "updatedAt": ago_rfc3339(5, 0),
            "url": "https://github.com/owner/repo/issues/11"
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
    assert_eq!(view["title"], "GitHub · owner/repo");
    let toolbar: Vec<&str> = view["toolbar"]
        .as_array()
        .unwrap()
        .iter()
        .map(|action| action["id"].as_str().unwrap())
        .collect();
    assert_eq!(toolbar, ["mode", "mine", "refresh"]);
    assert_eq!(view["toolbar"][0]["label"], "Pull requests");
    let choices: Vec<&str> = view["toolbar"][0]["choices"]
        .as_array()
        .unwrap()
        .iter()
        .map(|choice| choice["label"].as_str().unwrap())
        .collect();
    assert_eq!(choices, ["Pull requests", "Issues", "Closed"]);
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
    assert_eq!(actions.len(), 9);
    assert_eq!(actions[0]["id"], "open");
    assert_eq!(actions[0]["key"], "o");
    assert_eq!(actions[1]["id"], "checkout");
    assert_eq!(actions[1]["key"], "c");
    assert_eq!(
        actions[1]["confirm"]["title"],
        "Check out PR #3 (`feat/changes`) in owner/repo?"
    );
    assert_eq!(actions[2]["id"], "comment");
    assert_eq!(actions[2]["label"], "Comment");
    assert_eq!(actions[2]["key"], "C");
    assert_eq!(actions[2]["input"]["prompt"], "Comment on PR #3");
    assert_eq!(actions[2]["confirm"]["title"], "Post comment on PR #3?");
    assert_eq!(actions[2]["confirm"]["danger"], false);
    assert_eq!(actions[3]["id"], "close");
    assert_eq!(actions[3]["label"], "Close");
    assert_eq!(actions[3]["key"], "x");
    assert_eq!(
        actions[3]["confirm"]["title"],
        "Close PR #3 Changes requested with pending checks?"
    );
    assert_eq!(
        actions[3]["confirm"]["detail"],
        "The PR stays in the repository's closed list."
    );
    assert_eq!(actions[3]["confirm"]["danger"], false);
    assert_eq!(actions[4]["id"], "merge");
    assert_eq!(actions[4]["label"], "Merge");
    assert_eq!(actions[4]["key"], "g");
    assert_eq!(
        actions[4]["confirm"]["title"],
        "Merge PR #3 `Changes requested with pending checks` into `main`?"
    );
    assert_eq!(
        actions[4]["confirm"]["detail"],
        "Runs `gh pr merge --merge` on `owner/repo`. This changes the remote."
    );
    assert_eq!(actions[4]["confirm"]["danger"], true);
    assert_eq!(actions[5]["id"], "review");
    assert_eq!(actions[5]["label"], "Request review");
    assert_eq!(actions[5]["key"], "a");
    assert_eq!(actions[5]["input"]["prompt"], "Reviewer login for PR #3");
    assert_eq!(
        actions[5]["confirm"]["title"],
        "Request review on PR #3 Changes requested with pending checks?"
    );
    assert_eq!(actions[5]["confirm"]["danger"], false);
    assert_eq!(actions[6]["id"], "labels");
    assert_eq!(actions[6]["label"], "Labels on PR #3");
    assert_eq!(actions[6]["key"], "l");
    assert_eq!(actions[7]["id"], "assignees");
    assert_eq!(actions[7]["label"], "Assignees on PR #3");
    assert_eq!(actions[7]["key"], "A");
    assert_eq!(actions[8]["id"], "milestone");
    assert_eq!(actions[8]["label"], "Milestone on PR #3");
    assert_eq!(actions[8]["key"], "i");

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
        log.contains("--repo=github.com/owner/repo"),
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
    let mut seeded = serde_json::Map::new();
    seeded.insert(repo_key("repo"), json!({ "mode": "issues", "mine": true }));
    fs::write(&settings, Value::Object(seeded).to_string()).unwrap();

    let view = github::view("github", &github_origin(&fixture)).unwrap();
    assert_eq!(view["toolbar"][0]["label"], "Issues");
    let groups = view["groups"].as_array().unwrap();
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0]["rows"][0]["id"], "issue-10");
    let row = &groups[0]["rows"][0];
    assert_eq!(row["title"], "#10 Issue with labels");
    let subtitle = row["subtitle"].as_str().unwrap();
    assert!(subtitle.starts_with("erin · "), "{subtitle}");
    assert!(!subtitle.contains("comment"), "{subtitle}");
    assert!(subtitle.ends_with('d'), "{subtitle}");
    assert_eq!(badge_texts(row), ["bug"]);
    let actions = row["actions"].as_array().unwrap();
    assert_eq!(actions.len(), 6);
    assert_eq!(actions[0]["id"], "open");
    assert_eq!(actions[1]["id"], "comment");
    assert_eq!(actions[1]["key"], "C");
    assert_eq!(actions[2]["id"], "close");
    assert_eq!(actions[2]["label"], "Close issue");
    assert_eq!(actions[2]["key"], "x");
    assert_eq!(
        actions[2]["confirm"]["title"],
        "Close issue #10 Issue with labels?"
    );
    assert_eq!(
        actions[2]["confirm"]["detail"],
        "The issue stays in the repository's closed list."
    );
    assert_eq!(actions[2]["confirm"]["danger"], false);
    assert_eq!(actions[3]["id"], "labels");
    assert_eq!(actions[3]["label"], "Labels on issue #10");
    assert_eq!(actions[3]["key"], "l");
    assert_eq!(actions[4]["id"], "assignees");
    assert_eq!(actions[4]["label"], "Assignees on issue #10");
    assert_eq!(actions[4]["key"], "A");
    assert_eq!(actions[5]["id"], "milestone");
    assert_eq!(actions[5]["label"], "Milestone on issue #10");
    assert_eq!(actions[5]["key"], "i");

    let log = fs::read_to_string(&fixture.log).unwrap();
    assert!(log.contains("pr list"), "{log}");
    assert!(log.contains("--author @me"), "mine PR args: {log}");
    assert!(log.contains("--jq"), "rollups are reduced with --jq: {log}");
    assert!(log.contains("issue list"), "{log}");
    assert!(log.contains("--assignee @me"), "mine issue args: {log}");
    assert!(log.contains("--repo=github.com/owner/repo"), "{log}");
    let issue_line = log
        .lines()
        .find(|line| line.starts_with("issue list"))
        .expect("issue list invocation");
    assert!(
        !issue_line.contains("comments"),
        "issue fields drop comments: {issue_line}"
    );
}

#[test]
fn view_parses_large_pr_rollups_past_the_default_capture_cap() {
    let _lock = env_lock();
    let fixture = fixture();
    let mut prs = Vec::new();
    for number in 1..=50u64 {
        let checks: Vec<Value> = (0..15)
            .map(|index| {
                json!({
                    "__typename": "CheckRun",
                    "name": format!("check-{index}-with-a-fairly-long-workflow-name"),
                    "status": "COMPLETED",
                    "conclusion": "SUCCESS",
                    "startedAt": "2026-01-01T00:00:00Z",
                    "completedAt": "2026-01-01T00:01:00Z",
                    "detailsUrl": "https://github.com/owner/repo/actions/runs/123456789/job/987654321"
                })
            })
            .collect();
        prs.push(json!({
            "number": number,
            "title": format!("Large PR {number}"),
            "author": { "login": "alice" },
            "headRefName": format!("feat/{number}"),
            "baseRefName": "main",
            "isDraft": false,
            "reviewDecision": "APPROVED",
            "statusCheckRollup": checks,
            "labels": [],
            "updatedAt": ago_rfc3339(1, 0),
            "url": format!("https://github.com/owner/repo/pull/{number}"),
            "headRefOid": "abc123",
            "mergeable": "MERGEABLE"
        }));
    }
    let payload = Value::Array(prs).to_string();
    assert!(
        payload.len() > 64 * 1024,
        "fixture must exceed the old 64 KiB cap: {}",
        payload.len()
    );
    // Linux caps one env string at 128 KiB (MAX_ARG_STRLEN), so pass the
    // large payload through a file rather than FAKE_GH_PR_OUT.
    let payload_file = fixture.data_dir.path().join("large-prs.json");
    fs::write(&payload_file, &payload).unwrap();
    let _pr = EnvGuard::set("FAKE_GH_PR_OUT_FILE", payload_file.to_str().unwrap());
    let _issue = EnvGuard::set("FAKE_GH_ISSUE_OUT", "[]");

    let view = github::view("github", &github_origin(&fixture)).unwrap();
    assert!(view["error_text"].is_null(), "{view}");
    let rows: usize = view["groups"]
        .as_array()
        .unwrap()
        .iter()
        .map(|group| group["rows"].as_array().unwrap().len())
        .sum();
    assert_eq!(rows, 50);
    let row = row_by_id(&view, "pr-50");
    assert!(badge_texts(row).contains(&"Checks passed"));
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
    assert_eq!(
        view["title"], "GitHub",
        "non-GitHub host does not get a repo-suffixed title"
    );

    // No context repo at all.
    let none = github::view("github", &json!({ "view_id": "github", "context": {} })).unwrap();
    assert_eq!(none["empty_text"], "Open a terminal inside a GitHub repo");
    assert_eq!(none["title"], "GitHub");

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
        log.contains("auth status --hostname=ghe.example.com"),
        "{log}"
    );
    assert!(log.contains("--repo=ghe.example.com/org/tool"), "{log}");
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

fn init_git_repo(path: &Path) {
    let run = |args: &[&str]| {
        let output = Command::new("git")
            .args(args)
            .current_dir(path)
            .output()
            .expect("run git");
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    run(&["init", "-q", "-b", "main"]);
    run(&["config", "user.email", "test@example.com"]);
    run(&["config", "user.name", "Test User"]);
    fs::write(path.join("README.md"), "hello\n").unwrap();
    run(&["add", "README.md"]);
    run(&["commit", "-q", "-m", "Initial commit"]);
}

fn action_params_for_origin(
    fixture: &Fixture,
    action_id: &str,
    row_id: Option<&str>,
    origin: &str,
) -> Value {
    let mut args = json!({
        "view_id": "github",
        "action_id": action_id,
        "context": {
            "cwd": fixture.repo_root.path().to_string_lossy(),
            "repo_root": fixture.repo_root.path().to_string_lossy(),
            "remotes": [remote("origin", origin)],
        }
    });
    if let Some(row_id) = row_id {
        args["row_id"] = json!(row_id);
    }
    json!({ "command_id": action_id, "args": args })
}

fn action_params(fixture: &Fixture, action_id: &str, row_id: Option<&str>) -> Value {
    action_params_for_origin(
        fixture,
        action_id,
        row_id,
        "https://github.com/owner/repo.git",
    )
}

fn effect_types(result: &Value) -> Vec<&str> {
    result["effects"]
        .as_array()
        .unwrap()
        .iter()
        .map(|effect| effect["type"].as_str().unwrap())
        .collect()
}

const LABEL_LIST_JSON: &str = r#"[
    {"name":"bug"},
    {"name":"help wanted"},
    {"name":"size -- large"},
    {"name":"triaged"},
    {"name":"-dash"},
    {"name":"--flag"},
    {"name":"bad;rm"},
    {"name":"bug"}
]"#;

/// A syntactically valid choice id whose hash matches no fetched label.
fn label_choice_id(_name: &str) -> String {
    format!("a:{}", "0".repeat(16))
}

fn labels_action(row: &Value) -> &Value {
    row["actions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|action| action["id"] == "labels")
        .unwrap_or_else(|| panic!("labels action missing from {row}"))
}

fn assignees_action(row: &Value) -> &Value {
    row["actions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|action| action["id"] == "assignees")
        .unwrap_or_else(|| panic!("assignees action missing from {row}"))
}

fn milestone_action(row: &Value) -> &Value {
    row["actions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|action| action["id"] == "milestone")
        .unwrap_or_else(|| panic!("milestone action missing from {row}"))
}

fn choice_by_label<'a>(picker: &'a Value, label: &str) -> &'a Value {
    picker["choices"]
        .as_array()
        .unwrap()
        .iter()
        .find(|choice| choice["label"] == label)
        .unwrap_or_else(|| panic!("choice {label} missing from {picker}"))
}

fn read_argv(path: &Path) -> Vec<String> {
    fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

#[test]
fn view_action_keys_never_collide_with_host_keys() {
    let _lock = env_lock();
    let fixture = fixture();
    let _pr = EnvGuard::set("FAKE_GH_PR_OUT", pr_payload());
    let _issue = EnvGuard::set("FAKE_GH_ISSUE_OUT", issue_payload());
    let view = github::view("github", &github_origin(&fixture)).unwrap();
    let mut keys = Vec::new();
    for action in view["toolbar"].as_array().unwrap() {
        if let Some(key) = action["key"].as_str() {
            keys.push(key.to_string());
        }
    }
    for group in view["groups"].as_array().unwrap() {
        for row in group["rows"].as_array().unwrap() {
            for action in row["actions"].as_array().unwrap() {
                if let Some(key) = action["key"].as_str() {
                    keys.push(key.to_string());
                }
            }
        }
    }
    assert!(keys.iter().any(|key| key == "o"));
    assert!(keys.iter().any(|key| key == "c"));
    assert!(keys.iter().any(|key| key == "x"));
    assert!(keys.iter().any(|key| key == "g"));
    assert!(keys.iter().any(|key| key == "C"));
    assert!(keys.iter().any(|key| key == "a"));
    assert!(keys.iter().any(|key| key == "l"));
    assert!(keys.iter().any(|key| key == "A"));
    assert!(keys.iter().any(|key| key == "i"));
    for key in keys {
        assert!(
            !is_reserved_action_key(&key),
            "action key {key:?} collides with the host keys"
        );
    }
}

#[test]
fn mode_and_mine_actions_persist_settings_and_refresh() {
    let _lock = env_lock();
    let fixture = fixture();
    let _pr = EnvGuard::set("FAKE_GH_PR_OUT", pr_payload());
    let _issue = EnvGuard::set("FAKE_GH_ISSUE_OUT", issue_payload());

    let mut params = action_params(&fixture, "mode", None);
    params["args"]["choice_id"] = json!("issues");
    let result = github::execute("mode", &params).unwrap();
    assert_eq!(effect_types(&result), ["refresh"]);
    let settings: Value = serde_json::from_str(
        &fs::read_to_string(fixture.data_dir.path().join("settings.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(settings.get(repo_key("repo")).unwrap()["mode"], "issues");
    assert!(settings.get("github.com/owner/repo").is_none());
    let view = github::view("github", &github_origin(&fixture)).unwrap();
    assert_eq!(view["toolbar"][0]["label"], "Issues");

    let result = github::execute("mine", &action_params(&fixture, "mine", None)).unwrap();
    assert_eq!(effect_types(&result), ["refresh"]);
    let settings: Value = serde_json::from_str(
        &fs::read_to_string(fixture.data_dir.path().join("settings.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(settings.get(repo_key("repo")).unwrap()["mine"], true);
    github::view("github", &github_origin(&fixture)).unwrap();
    let log = fs::read_to_string(&fixture.log).unwrap();
    assert!(log.contains("--author @me"), "{log}");
    assert!(log.contains("--assignee @me"), "{log}");
}

#[test]
fn open_action_returns_validated_open_url_and_rejects_bad_urls() {
    let _lock = env_lock();
    let fixture = fixture();
    let _pr = EnvGuard::set("FAKE_GH_PR_OUT", pr_payload());
    let _issue = EnvGuard::set("FAKE_GH_ISSUE_OUT", issue_payload());
    github::view("github", &github_origin(&fixture)).unwrap();

    let result = github::execute("open", &action_params(&fixture, "open", Some("pr-1"))).unwrap();
    assert_eq!(effect_types(&result), ["open_url"]);
    assert_eq!(
        result["effects"][0]["url"],
        "https://github.com/owner/repo/pull/1"
    );

    let issue =
        github::execute("open", &action_params(&fixture, "open", Some("issue-10"))).unwrap();
    assert_eq!(
        issue["effects"][0]["url"],
        "https://github.com/owner/repo/issues/10"
    );

    assert_eq!(
        github::validate_row_url("https://github.com/owner/repo/pull/1", "github.com").unwrap(),
        "https://github.com/owner/repo/pull/1"
    );
    for bad in [
        "http://github.com/owner/repo/pull/1",
        "https://evil.example.com/owner/repo/pull/1",
        "https://user:pw@github.com/owner/repo/pull/1",
        "https://github.com.evil.example/owner/repo/pull/1",
        "https://github.com:8443/owner/repo/pull/1",
        "not a url",
    ] {
        assert!(
            github::validate_row_url(bad, "github.com").is_err(),
            "should reject {bad}"
        );
    }
    assert_eq!(
        github::validate_row_url(
            "https://ghe.example.com:8443/org/tool/pull/1",
            "ghe.example.com:8443"
        )
        .unwrap(),
        "https://ghe.example.com:8443/org/tool/pull/1"
    );
    for bad in [
        "https://ghe.example.com:9443/org/tool/pull/1",
        "https://ghe.example.com:abc/org/tool/pull/1",
    ] {
        assert!(
            github::validate_row_url(bad, "ghe.example.com:8443").is_err(),
            "should reject {bad}"
        );
        assert!(
            github::validate_row_url(bad, "ghe.example.com").is_err(),
            "should reject {bad}"
        );
    }
    assert!(
        github::validate_row_url(
            "https://ghe.example.com/org/tool/pull/1",
            "ghe.example.com:8443"
        )
        .is_err(),
        "repository port requires the matching URL port"
    );
    assert_eq!(
        github::validate_row_url("https://ghe.example.com/org/tool/pull/1", "ghe.example.com")
            .unwrap(),
        "https://ghe.example.com/org/tool/pull/1"
    );

    // A poisoned cache URL is refused with a notice, never opened.
    let cache_dir = fixture.data_dir.path().join("cache");
    let cache_file = fs::read_dir(&cache_dir)
        .unwrap()
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .find(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.ends_with("-all.json"))
        })
        .expect("rows cache file");
    let mut cache: Value = serde_json::from_str(&fs::read_to_string(&cache_file).unwrap()).unwrap();
    cache["prs"][0]["url"] = json!("http://github.com/owner/repo/pull/1");
    fs::write(&cache_file, cache.to_string()).unwrap();
    let refused = github::execute("open", &action_params(&fixture, "open", Some("pr-1"))).unwrap();
    assert_eq!(effect_types(&refused), ["notice"]);
    assert_eq!(refused["effects"][0]["tone"], "error");
}

#[test]
fn settings_lock_preserves_entries_and_corrupt_file_is_kept() {
    let _lock = env_lock();
    let fixture = fixture();
    let settings_path = fixture.data_dir.path().join("settings.json");
    fs::write(&settings_path, "{ not valid json").unwrap();
    let mut params = action_params(&fixture, "mode", None);
    params["args"]["choice_id"] = json!("issues");
    let result = github::execute("mode", &params).unwrap();
    assert_eq!(effect_types(&result), ["refresh"]);
    assert_eq!(
        fs::read_to_string(fixture.data_dir.path().join("settings.json.corrupt")).unwrap(),
        "{ not valid json"
    );
    let settings: Value =
        serde_json::from_str(&fs::read_to_string(&settings_path).unwrap()).unwrap();
    assert_eq!(settings.get(repo_key("repo")).unwrap()["mode"], "issues");

    // Concurrent read-modify-write passes must not drop each other's entries.
    let root = fixture.repo_root.path().to_string_lossy().to_string();
    let handles: Vec<_> = (0..8)
        .map(|index| {
            let root = root.clone();
            std::thread::spawn(move || {
                let name = format!("repo{index}");
                let params = json!({
                    "command_id": "mode",
                    "args": {
                        "view_id": "github",
                        "action_id": "mode",
                        "choice_id": "issues",
                        "context": {
                            "cwd": root,
                            "repo_root": root,
                            "remotes": [{
                                "name": "origin",
                                "url": format!("https://github.com/owner/{name}.git")
                            }]
                        }
                    }
                });
                github::execute("mode", &params).unwrap();
            })
        })
        .collect();
    for handle in handles {
        handle.join().unwrap();
    }
    let settings: Value =
        serde_json::from_str(&fs::read_to_string(&settings_path).unwrap()).unwrap();
    for index in 0..8 {
        let key = repo_key(&format!("repo{index}"));
        assert!(
            settings.get(&key).is_some(),
            "entry {index} lost from {settings}"
        );
    }
    assert!(!fixture.data_dir.path().join("settings.json.lock").exists());
}

#[test]
fn cache_keys_are_hashed_and_separated_by_mine_filter() {
    let _lock = env_lock();
    let fixture = fixture();
    let _pr = EnvGuard::set("FAKE_GH_PR_OUT", pr_payload());
    let _issue = EnvGuard::set("FAKE_GH_ISSUE_OUT", "[]");
    github::view("github", &github_origin(&fixture)).unwrap();
    let cache_dir = fixture.data_dir.path().join("cache");
    let all_name = format!("{}-all.json", repo_key("repo"));
    let mine_name = format!("{}-mine.json", repo_key("repo"));
    let labels_name = format!("{}-labels.json", repo_key("repo"));
    let assignees_name = format!("{}-assignees.json", repo_key("repo"));
    let milestones_name = format!("{}-milestones.json", repo_key("repo"));
    let mut names: Vec<String> = fs::read_dir(&cache_dir)
        .unwrap()
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(
        names,
        vec![
            all_name.clone(),
            assignees_name.clone(),
            labels_name.clone(),
            milestones_name.clone()
        ]
    );

    // Toggle Mine, then fail the fetch: only the all-cache exists, so the
    // view must not leak rows from the other filter.
    github::execute("mine", &action_params(&fixture, "mine", None)).unwrap();
    {
        let _pr_out = EnvGuard::remove("FAKE_GH_PR_OUT");
        let _pr_exit = EnvGuard::set("FAKE_GH_PR_EXIT", "1");
        let _pr_err = EnvGuard::set("FAKE_GH_PR_ERR", "flow failed");
        let view = github::view("github", &github_origin(&fixture)).unwrap();
        assert!(view["groups"].as_array().unwrap().is_empty(), "{view}");
        let error = view["error_text"].as_str().unwrap_or("");
        assert!(error.contains("flow failed"), "{view}");
    }

    github::view("github", &github_origin(&fixture)).unwrap();
    let mut names: Vec<String> = fs::read_dir(&cache_dir)
        .unwrap()
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(
        names,
        [
            all_name,
            assignees_name,
            labels_name,
            milestones_name,
            mine_name
        ]
    );
    assert_eq!(names[0].len(), 64 + "-all.json".len());
}

#[test]
fn open_install_action_opens_the_cli_site() {
    let _lock = env_lock();
    let fixture = fixture();
    let result = github::execute(
        "open_install",
        &action_params(&fixture, "open_install", None),
    )
    .unwrap();
    assert_eq!(effect_types(&result), ["open_url"]);
    assert_eq!(result["effects"][0]["url"], "https://cli.github.com");
}

#[test]
fn checkout_success_emits_notice_and_refresh_with_repo_flag() {
    let _lock = env_lock();
    let fixture = fixture();
    init_git_repo(fixture.repo_root.path());
    let _pr = EnvGuard::set("FAKE_GH_PR_OUT", pr_payload());
    let _issue = EnvGuard::set("FAKE_GH_ISSUE_OUT", issue_payload());
    github::view("github", &github_origin(&fixture)).unwrap();

    let result = github::execute(
        "checkout",
        &action_params(&fixture, "checkout", Some("pr-1")),
    )
    .unwrap();
    assert_eq!(effect_types(&result), ["notice", "refresh"]);
    assert_eq!(result["effects"][0]["tone"], "ok");
    assert_eq!(result["effects"][0]["text"], "Checked out PR #1");
    let log = fs::read_to_string(&fixture.log).unwrap();
    assert!(
        log.contains("pr checkout 1 --repo=github.com/owner/repo"),
        "{log}"
    );

    // Issues cannot be checked out.
    let issue = github::execute(
        "checkout",
        &action_params(&fixture, "checkout", Some("issue-10")),
    )
    .unwrap();
    assert_eq!(effect_types(&issue), ["notice"]);
    assert_eq!(issue["effects"][0]["tone"], "error");
}

#[test]
fn checkout_refuses_dirty_tree_and_in_progress_operations() {
    let _lock = env_lock();
    let fixture = fixture();
    let root = fixture.repo_root.path();
    init_git_repo(root);
    let _pr = EnvGuard::set("FAKE_GH_PR_OUT", pr_payload());
    let _issue = EnvGuard::set("FAKE_GH_ISSUE_OUT", issue_payload());
    github::view("github", &github_origin(&fixture)).unwrap();

    fs::write(root.join("README.md"), "changed\n").unwrap();
    let dirty = github::execute(
        "checkout",
        &action_params(&fixture, "checkout", Some("pr-1")),
    )
    .unwrap();
    assert_eq!(effect_types(&dirty), ["notice"]);
    assert_eq!(dirty["effects"][0]["tone"], "error");
    assert!(
        dirty["effects"][0]["text"]
            .as_str()
            .unwrap()
            .contains("dirty"),
        "{dirty}"
    );
    assert!(
        !fs::read_to_string(&fixture.log)
            .unwrap_or_default()
            .contains("pr checkout"),
        "dirty work tree must not invoke gh pr checkout"
    );

    let restore = Command::new("git")
        .args(["checkout", "--", "README.md"])
        .current_dir(root)
        .output()
        .unwrap();
    assert!(restore.status.success());
    fs::write(root.join(".git/MERGE_HEAD"), "deadbeef\n").unwrap();
    let in_progress = github::execute(
        "checkout",
        &action_params(&fixture, "checkout", Some("pr-1")),
    )
    .unwrap();
    assert_eq!(effect_types(&in_progress), ["notice"]);
    let text = in_progress["effects"][0]["text"].as_str().unwrap();
    assert!(
        text.contains("MERGE_HEAD") && text.contains("in progress"),
        "{text}"
    );
    assert!(
        !fs::read_to_string(&fixture.log)
            .unwrap_or_default()
            .contains("pr checkout")
    );
}

#[test]
fn open_and_checkout_require_host_authentication() {
    let _lock = env_lock();
    let fixture = fixture();
    let _pr = EnvGuard::set("FAKE_GH_PR_OUT", pr_payload());
    let _issue = EnvGuard::set("FAKE_GH_ISSUE_OUT", issue_payload());
    github::view("github", &github_origin(&fixture)).unwrap();
    init_git_repo(fixture.repo_root.path());

    let _auth = EnvGuard::set("FAKE_GH_AUTH_EXIT", "1");
    fs::write(&fixture.log, "").unwrap();

    let opened = github::execute("open", &action_params(&fixture, "open", Some("pr-1"))).unwrap();
    assert_eq!(effect_types(&opened), ["notice"]);
    assert_eq!(opened["effects"][0]["tone"], "error");
    assert_eq!(opened["effects"][0]["text"], "Run `gh auth login`");

    let checkout = github::execute(
        "checkout",
        &action_params(&fixture, "checkout", Some("pr-1")),
    )
    .unwrap();
    assert_eq!(effect_types(&checkout), ["notice"]);
    assert_eq!(checkout["effects"][0]["text"], "Run `gh auth login`");

    let log = fs::read_to_string(&fixture.log).unwrap();
    assert_eq!(
        log.lines()
            .filter(|line| line.starts_with("auth status --hostname=github.com"))
            .count(),
        2,
        "one auth probe per open/checkout call: {log}"
    );
    assert!(
        !log.contains("pr checkout"),
        "unauthenticated checkout must not invoke gh pr checkout"
    );
}

#[test]
fn checkout_refuses_bisect_sequencer_and_non_repository() {
    let _lock = env_lock();
    let fixture = fixture();
    let root = fixture.repo_root.path();
    let _pr = EnvGuard::set("FAKE_GH_PR_OUT", pr_payload());
    let _issue = EnvGuard::set("FAKE_GH_ISSUE_OUT", issue_payload());
    github::view("github", &github_origin(&fixture)).unwrap();

    // Not a git repository: git rev-parse fails and checkout is refused.
    let not_repo = github::execute(
        "checkout",
        &action_params(&fixture, "checkout", Some("pr-1")),
    )
    .unwrap();
    assert_eq!(effect_types(&not_repo), ["notice"]);
    assert_eq!(not_repo["effects"][0]["tone"], "error");
    let text = not_repo["effects"][0]["text"].as_str().unwrap();
    assert!(
        text.contains("Could not inspect repository state"),
        "{text}"
    );

    init_git_repo(root);
    fs::write(root.join(".git/BISECT_LOG"), "deadbeef\n").unwrap();
    let bisect = github::execute(
        "checkout",
        &action_params(&fixture, "checkout", Some("pr-1")),
    )
    .unwrap();
    let text = bisect["effects"][0]["text"].as_str().unwrap();
    assert!(text.contains("BISECT_LOG"), "{text}");
    fs::remove_file(root.join(".git/BISECT_LOG")).unwrap();

    fs::create_dir_all(root.join(".git/sequencer")).unwrap();
    let sequencer = github::execute(
        "checkout",
        &action_params(&fixture, "checkout", Some("pr-1")),
    )
    .unwrap();
    let text = sequencer["effects"][0]["text"].as_str().unwrap();
    assert!(text.contains("sequencer"), "{text}");
    assert!(
        !fs::read_to_string(&fixture.log)
            .unwrap_or_default()
            .contains("pr checkout"),
        "refused checkouts must not invoke gh pr checkout"
    );
}

#[test]
fn checkout_failure_notice_strips_tokens() {
    let _lock = env_lock();
    let fixture = fixture();
    init_git_repo(fixture.repo_root.path());
    let _pr = EnvGuard::set("FAKE_GH_PR_OUT", pr_payload());
    let _issue = EnvGuard::set("FAKE_GH_ISSUE_OUT", issue_payload());
    github::view("github", &github_origin(&fixture)).unwrap();
    let _exit = EnvGuard::set("FAKE_GH_CHECKOUT_EXIT", "1");
    let _err = EnvGuard::set("FAKE_GH_CHECKOUT_ERR", "fatal: ghp_CHECKOUTSECRET rejected");
    let result = github::execute(
        "checkout",
        &action_params(&fixture, "checkout", Some("pr-3")),
    )
    .unwrap();
    assert_eq!(effect_types(&result), ["notice"]);
    let text = result["effects"][0]["text"].as_str().unwrap();
    assert!(text.contains("Checkout failed"), "{text}");
    assert!(text.contains("[redacted]"), "{text}");
    assert!(!text.contains("ghp_CHECKOUTSECRET"), "{text}");
}

#[test]
fn close_pr_and_issue_run_gh_clear_cache_and_refresh() {
    let _lock = env_lock();
    let fixture = fixture();
    init_git_repo(fixture.repo_root.path());
    let _pr = EnvGuard::set("FAKE_GH_PR_OUT", pr_payload());
    let _issue = EnvGuard::set("FAKE_GH_ISSUE_OUT", issue_payload());
    github::view("github", &github_origin(&fixture)).unwrap();

    let result = github::execute("close", &action_params(&fixture, "close", Some("pr-1"))).unwrap();
    assert_eq!(effect_types(&result), ["notice", "refresh"]);
    assert_eq!(result["effects"][0]["tone"], "ok");
    assert_eq!(result["effects"][0]["text"], "Closed PR #1");
    // The close dropped the cached rows; refresh re-populates before the next action.
    github::view("github", &github_origin(&fixture)).unwrap();
    let closing =
        github::execute("close", &action_params(&fixture, "close", Some("issue-10"))).unwrap();
    assert_eq!(effect_types(&closing), ["notice", "refresh"]);
    assert_eq!(closing["effects"][0]["tone"], "ok");
    assert_eq!(closing["effects"][0]["text"], "Closed issue #10");

    let log = fs::read_to_string(&fixture.log).unwrap();
    assert!(
        log.lines()
            .any(|line| line == "pr close 1 --repo=github.com/owner/repo"),
        "{log}"
    );
    assert!(
        log.lines()
            .any(|line| line == "issue close 10 --repo=github.com/owner/repo"),
        "{log}"
    );
    assert_eq!(
        cache_file_names(&fixture),
        surviving_list_caches(),
        "successful close drops rows and labels but keeps candidate lists"
    );

    let unknown = github::execute(
        "close",
        &action_params(&fixture, "close", Some("discussion-5")),
    )
    .unwrap();
    assert_eq!(effect_types(&unknown), ["notice"]);
    assert_eq!(unknown["effects"][0]["text"], "Unknown row");
}

#[test]
fn merge_refuses_on_cached_conflict_and_fresh_view_states() {
    let _lock = env_lock();
    let fixture = fixture();
    init_git_repo(fixture.repo_root.path());
    let _pr = EnvGuard::set("FAKE_GH_PR_OUT", pr_payload());
    let _issue = EnvGuard::set("FAKE_GH_ISSUE_OUT", issue_payload());
    github::view("github", &github_origin(&fixture)).unwrap();

    // Cached row carries the Conflicts badge (pr-3): refuse before gh runs.
    let cached = github::execute("merge", &action_params(&fixture, "merge", Some("pr-3"))).unwrap();
    assert_eq!(effect_types(&cached), ["notice"]);
    assert_eq!(cached["effects"][0]["tone"], "error");
    assert_eq!(
        cached["effects"][0]["text"],
        "PR has conflicts; resolve them on GitHub first"
    );

    let log = fs::read_to_string(&fixture.log).unwrap();
    assert!(!log.contains("pr merge"), "{log}");
    assert!(!log.contains("pr view"), "{log}");

    // Fresh view says conflicting.
    let _conflict = EnvGuard::set(
        "FAKE_GH_VIEW_OUT",
        r#"{"state":"OPEN","mergeable":"CONFLICTING","reviewDecision":"APPROVED"}"#,
    );
    let fresh = github::execute("merge", &action_params(&fixture, "merge", Some("pr-1"))).unwrap();
    assert_eq!(effect_types(&fresh), ["notice"]);
    assert_eq!(
        fresh["effects"][0]["text"],
        "Cannot merge right now: PR has conflicts"
    );
    let log = fs::read_to_string(&fixture.log).unwrap();
    assert!(
        log.lines().any(|line| {
            line == "pr view 1 --json state,mergeable,reviewDecision --repo=github.com/owner/repo"
        }),
        "{log}"
    );
    assert!(!log.contains("pr merge"), "{log}");
    drop(_conflict);

    // Fresh view says the PR is no longer open.
    let _merged = EnvGuard::set(
        "FAKE_GH_VIEW_OUT",
        r#"{"state":"MERGED","mergeable":"MERGEABLE","reviewDecision":"APPROVED"}"#,
    );
    let merged = github::execute("merge", &action_params(&fixture, "merge", Some("pr-1"))).unwrap();
    assert_eq!(
        merged["effects"][0]["text"],
        "Cannot merge right now: PR is already merged"
    );
    drop(_merged);

    // Fresh view says mergeability is unknown.
    let _unknown = EnvGuard::set(
        "FAKE_GH_VIEW_OUT",
        r#"{"state":"OPEN","mergeable":"UNKNOWN","reviewDecision":"APPROVED"}"#,
    );
    let unknown =
        github::execute("merge", &action_params(&fixture, "merge", Some("pr-1"))).unwrap();
    assert_eq!(
        unknown["effects"][0]["text"],
        "Cannot merge right now: mergeability is not known yet; try again"
    );
    assert!(
        !fs::read_to_string(&fixture.log)
            .unwrap()
            .contains("pr merge"),
        "refused merges must not invoke gh pr merge"
    );
}

#[test]
fn merge_runs_gh_merge_and_refreshes_when_fresh_state_is_mergeable() {
    let _lock = env_lock();
    let fixture = fixture();
    init_git_repo(fixture.repo_root.path());
    let _pr = EnvGuard::set("FAKE_GH_PR_OUT", pr_payload());
    let _issue = EnvGuard::set("FAKE_GH_ISSUE_OUT", issue_payload());
    let _view = EnvGuard::set(
        "FAKE_GH_VIEW_OUT",
        r#"{"state":"OPEN","mergeable":"MERGEABLE","reviewDecision":"APPROVED"}"#,
    );
    github::view("github", &github_origin(&fixture)).unwrap();

    let result = github::execute("merge", &action_params(&fixture, "merge", Some("pr-1"))).unwrap();
    assert_eq!(effect_types(&result), ["notice", "refresh"]);
    assert_eq!(result["effects"][0]["tone"], "ok");
    assert_eq!(result["effects"][0]["text"], "Merged PR #1");
    let log = fs::read_to_string(&fixture.log).unwrap();
    assert!(
        log.lines()
            .any(|line| line == "pr merge 1 --merge --repo=github.com/owner/repo"),
        "{log}"
    );
    assert!(
        log.contains("pr view 1 --json state,mergeable,reviewDecision"),
        "{log}"
    );
    assert_eq!(
        cache_file_names(&fixture),
        surviving_list_caches(),
        "successful merge drops rows and labels but keeps candidate lists"
    );
}

#[test]
fn merge_refuses_issues_and_ignores_local_operations() {
    let _lock = env_lock();
    let fixture = fixture();
    init_git_repo(fixture.repo_root.path());
    let _pr = EnvGuard::set("FAKE_GH_PR_OUT", pr_payload());
    let _issue = EnvGuard::set("FAKE_GH_ISSUE_OUT", issue_payload());
    let _view = EnvGuard::set(
        "FAKE_GH_VIEW_OUT",
        r#"{"state":"OPEN","mergeable":"MERGEABLE","reviewDecision":"APPROVED"}"#,
    );
    github::view("github", &github_origin(&fixture)).unwrap();

    let issue =
        github::execute("merge", &action_params(&fixture, "merge", Some("issue-10"))).unwrap();
    assert_eq!(effect_types(&issue), ["notice"]);
    assert_eq!(issue["effects"][0]["tone"], "error");
    assert_eq!(
        issue["effects"][0]["text"],
        "Merge is only available for pull requests"
    );

    // Merging does not touch the local tree, so local operation markers do not block it.
    let root = fixture.repo_root.path();
    fs::write(root.join(".git/MERGE_HEAD"), "deadbeef\n").unwrap();
    let merged = github::execute("merge", &action_params(&fixture, "merge", Some("pr-1"))).unwrap();
    assert_eq!(effect_types(&merged), ["notice", "refresh"]);
    assert_eq!(merged["effects"][0]["tone"], "ok");
    let log = fs::read_to_string(&fixture.log).unwrap();
    assert!(
        log.lines()
            .any(|line| line == "pr merge 1 --merge --repo=github.com/owner/repo"),
        "{log}"
    );
}

#[test]
fn close_merge_and_checkout_refuse_rows_from_another_repository() {
    let _lock = env_lock();
    let fixture = fixture();
    init_git_repo(fixture.repo_root.path());
    let _pr = EnvGuard::set("FAKE_GH_PR_OUT", pr_payload());
    let _issue = EnvGuard::set("FAKE_GH_ISSUE_OUT", issue_payload());
    let _view = EnvGuard::set(
        "FAKE_GH_VIEW_OUT",
        r#"{"state":"OPEN","mergeable":"MERGEABLE","reviewDecision":"APPROVED"}"#,
    );
    // Cache the rows for owner/repo-a only.
    let params_a = view_params(
        &fixture,
        vec![remote("origin", "https://github.com/owner/repo-a.git")],
    );
    github::view("github", &params_a).unwrap();

    // The focused context switched to owner/repo-b; the row ids came from repo-a.
    let other = "https://github.com/owner/repo-b.git";
    let cases = [
        (
            "close",
            "pr-1",
            "PR #1 is not in this repository's view; refresh and try again",
        ),
        (
            "close",
            "issue-10",
            "Issue #10 is not in this repository's view; refresh and try again",
        ),
        (
            "merge",
            "pr-1",
            "PR #1 is not in this repository's view; refresh and try again",
        ),
        (
            "checkout",
            "pr-1",
            "PR #1 is not in this repository's view; refresh and try again",
        ),
    ];
    for (action, row_id, expected) in cases {
        let result = github::execute(
            action,
            &action_params_for_origin(&fixture, action, Some(row_id), other),
        )
        .unwrap();
        assert_eq!(
            effect_types(&result),
            ["notice"],
            "{action} {row_id}: {result}"
        );
        assert_eq!(
            result["effects"][0]["tone"], "warn",
            "{action} {row_id}: {result}"
        );
        assert_eq!(
            result["effects"][0]["text"], expected,
            "{action} {row_id}: {result}"
        );
    }
    let log = fs::read_to_string(&fixture.log).unwrap();
    for forbidden in [
        "pr close",
        "issue close",
        "pr merge",
        "pr checkout",
        "pr view",
    ] {
        assert!(
            !log.contains(forbidden),
            "{forbidden} ran for another repo: {log}"
        );
    }
}

#[test]
fn merge_refuses_invalid_fresh_view_json_and_slow_preflight() {
    let _lock = env_lock();
    let fixture = fixture();
    init_git_repo(fixture.repo_root.path());
    let _pr = EnvGuard::set("FAKE_GH_PR_OUT", pr_payload());
    let _issue = EnvGuard::set("FAKE_GH_ISSUE_OUT", issue_payload());
    github::view("github", &github_origin(&fixture)).unwrap();

    let _garbage = EnvGuard::set("FAKE_GH_VIEW_OUT", "not json");
    let invalid =
        github::execute("merge", &action_params(&fixture, "merge", Some("pr-1"))).unwrap();
    assert_eq!(effect_types(&invalid), ["notice"]);
    assert_eq!(invalid["effects"][0]["tone"], "error");
    assert_eq!(
        invalid["effects"][0]["text"],
        "Cannot merge right now: gh pr view returned invalid JSON"
    );
    drop(_garbage);

    // A preflight slower than the 10 s cap refuses instead of spending the action budget.
    let _slow = EnvGuard::set("FAKE_GH_VIEW_SLEEP", "11");
    let started = std::time::Instant::now();
    let slow = github::execute("merge", &action_params(&fixture, "merge", Some("pr-1"))).unwrap();
    let elapsed = started.elapsed();
    assert!(
        elapsed < std::time::Duration::from_secs(13),
        "merge preflight must be capped: {elapsed:?}"
    );
    assert_eq!(effect_types(&slow), ["notice"]);
    assert_eq!(slow["effects"][0]["tone"], "error");
    assert_eq!(
        slow["effects"][0]["text"],
        "Could not verify the PR's status in time; try again"
    );
    let log = fs::read_to_string(&fixture.log).unwrap();
    assert!(!log.contains("pr merge"), "{log}");
}

#[test]
fn close_and_merge_refuse_missing_rows_and_non_github_remotes() {
    let _lock = env_lock();
    let fixture = fixture();
    init_git_repo(fixture.repo_root.path());

    for action in ["close", "merge", "checkout"] {
        let no_row = github::execute(action, &action_params(&fixture, action, None)).unwrap();
        assert_eq!(effect_types(&no_row), ["notice"], "{action}: {no_row}");
        assert_eq!(no_row["effects"][0]["text"], "No row selected", "{action}");
    }

    for (action, row_id) in [("close", "pr-1"), ("close", "issue-10"), ("merge", "pr-1")] {
        let mut params = action_params(&fixture, action, Some(row_id));
        params["args"]["context"]["remotes"] = json!([]);
        let non_github = github::execute(action, &params).unwrap();
        assert_eq!(
            effect_types(&non_github),
            ["notice"],
            "{action}: {non_github}"
        );
        assert_eq!(non_github["effects"][0]["tone"], "error", "{action}");
        assert_eq!(
            non_github["effects"][0]["text"], "Not a GitHub repository",
            "{action}"
        );
    }
}

#[test]
fn close_and_merge_require_host_authentication() {
    let _lock = env_lock();
    let fixture = fixture();
    init_git_repo(fixture.repo_root.path());
    let _pr = EnvGuard::set("FAKE_GH_PR_OUT", pr_payload());
    let _issue = EnvGuard::set("FAKE_GH_ISSUE_OUT", issue_payload());
    github::view("github", &github_origin(&fixture)).unwrap();
    let _auth = EnvGuard::set("FAKE_GH_AUTH_EXIT", "1");
    fs::write(&fixture.log, "").unwrap();

    for (action, row) in [("close", "pr-1"), ("merge", "pr-1"), ("close", "issue-10")] {
        let result = github::execute(action, &action_params(&fixture, action, Some(row))).unwrap();
        assert_eq!(effect_types(&result), ["notice"]);
        assert_eq!(result["effects"][0]["tone"], "error");
        assert_eq!(result["effects"][0]["text"], "Run `gh auth login`");
    }
    let log = fs::read_to_string(&fixture.log).unwrap();
    assert!(!log.contains("pr close"), "{log}");
    assert!(!log.contains("issue close"), "{log}");
    assert!(!log.contains("pr merge"), "{log}");
    assert!(!log.contains("pr view"), "{log}");
}

#[test]
fn close_and_merge_failures_surface_redacted_stderr() {
    let _lock = env_lock();
    let fixture = fixture();
    init_git_repo(fixture.repo_root.path());
    let _pr = EnvGuard::set("FAKE_GH_PR_OUT", pr_payload());
    let _issue = EnvGuard::set("FAKE_GH_ISSUE_OUT", issue_payload());
    let _view = EnvGuard::set(
        "FAKE_GH_VIEW_OUT",
        r#"{"state":"OPEN","mergeable":"MERGEABLE","reviewDecision":"APPROVED"}"#,
    );
    github::view("github", &github_origin(&fixture)).unwrap();

    let merge_secret = "ghp_MERGESECRET";
    let _merge_exit = EnvGuard::set("FAKE_GH_MERGE_EXIT", "1");
    let _merge_err = EnvGuard::set(
        "FAKE_GH_MERGE_ERR",
        format!("merged rejected {merge_secret}"),
    );
    let merged = github::execute("merge", &action_params(&fixture, "merge", Some("pr-1"))).unwrap();
    assert_eq!(effect_types(&merged), ["notice"]);
    assert_eq!(merged["effects"][0]["tone"], "error");
    let text = merged["effects"][0]["text"].as_str().unwrap();
    assert!(text.contains("Merge failed"), "{text}");
    assert!(!text.contains(merge_secret), "{text}");
    assert!(!merged.to_string().contains(merge_secret));

    let close_secret = "github_pat_close_SECRET";
    let _close_exit = EnvGuard::set("FAKE_GH_CLOSE_EXIT", "1");
    let _close_err = EnvGuard::set(
        "FAKE_GH_CLOSE_ERR",
        format!("close rejected {close_secret}"),
    );
    let closed = github::execute("close", &action_params(&fixture, "close", Some("pr-1"))).unwrap();
    assert_eq!(effect_types(&closed), ["notice"]);
    assert_eq!(closed["effects"][0]["tone"], "error");
    let text = closed["effects"][0]["text"].as_str().unwrap();
    assert!(text.contains("Close failed"), "{text}");
    assert!(!text.contains(close_secret), "{text}");
    assert!(!closed.to_string().contains(close_secret));

    let issue_closed =
        github::execute("close", &action_params(&fixture, "close", Some("issue-10"))).unwrap();
    assert_eq!(effect_types(&issue_closed), ["notice"]);
    let text = issue_closed["effects"][0]["text"].as_str().unwrap();
    assert!(text.contains("Close failed"), "{text}");
    assert!(!text.contains(close_secret), "{text}");
}

#[test]
fn mode_picker_has_three_choices_and_closed_mode_lists_from_closed_cache() {
    let _lock = env_lock();
    let fixture = fixture();
    let _pr = EnvGuard::set("FAKE_GH_PR_OUT", pr_payload());
    let _issue = EnvGuard::set("FAKE_GH_ISSUE_OUT", issue_payload());
    let _closed_pr = EnvGuard::set("FAKE_GH_CLOSED_PR_OUT", closed_pr_payload());
    let _closed_issue = EnvGuard::set("FAKE_GH_CLOSED_ISSUE_OUT", closed_issue_payload());

    let mut params = action_params(&fixture, "mode", None);
    params["args"]["choice_id"] = json!("closed");
    let result = github::execute("mode", &params).unwrap();
    assert_eq!(effect_types(&result), ["refresh"]);
    let settings: Value = serde_json::from_str(
        &fs::read_to_string(fixture.data_dir.path().join("settings.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(settings.get(repo_key("repo")).unwrap()["mode"], "closed");

    let view = github::view("github", &github_origin(&fixture)).unwrap();
    assert_eq!(view["toolbar"][0]["label"], "Closed");
    let choices: Vec<&str> = view["toolbar"][0]["choices"]
        .as_array()
        .unwrap()
        .iter()
        .map(|choice| choice["label"].as_str().unwrap())
        .collect();
    assert_eq!(choices, ["Pull requests", "Issues", "Closed"]);
    let group_titles: Vec<&str> = view["groups"]
        .as_array()
        .unwrap()
        .iter()
        .map(|group| group["title"].as_str().unwrap())
        .collect();
    assert_eq!(group_titles, ["Closed pull requests", "Closed issues"]);

    let pr = row_by_id(&view, "pr-7");
    let pr_actions = pr["actions"].as_array().unwrap();
    assert_eq!(pr_actions.len(), 6);
    assert_eq!(pr_actions[0]["id"], "open");
    assert_eq!(pr_actions[1]["id"], "comment");
    assert_eq!(pr_actions[2]["id"], "reopen");
    assert_eq!(pr_actions[2]["label"], "Reopen");
    assert!(!is_reserved_action_key(
        pr_actions[2]["key"].as_str().unwrap()
    ));
    assert_eq!(
        pr_actions[2]["confirm"]["title"],
        "Reopen PR #7 Closed fix?"
    );
    assert_eq!(pr_actions[2]["confirm"]["danger"], false);
    assert_eq!(pr_actions[3]["id"], "labels");
    assert_eq!(pr_actions[3]["label"], "Labels on PR #7");
    assert_eq!(pr_actions[3]["key"], "l");
    assert_eq!(pr_actions[4]["id"], "assignees");
    assert_eq!(pr_actions[4]["label"], "Assignees on PR #7");
    assert_eq!(pr_actions[4]["key"], "A");
    assert_eq!(pr_actions[5]["id"], "milestone");
    assert_eq!(pr_actions[5]["label"], "Milestone on PR #7");
    assert_eq!(pr_actions[5]["key"], "i");

    let issue = row_by_id(&view, "issue-11");
    let issue_actions = issue["actions"].as_array().unwrap();
    assert_eq!(issue_actions.len(), 6);
    assert_eq!(issue_actions[2]["id"], "reopen");
    assert_eq!(
        issue_actions[2]["confirm"]["title"],
        "Reopen issue #11 Closed issue?"
    );
    assert_eq!(issue_actions[3]["id"], "labels");
    assert_eq!(issue_actions[3]["label"], "Labels on issue #11");
    assert_eq!(issue_actions[4]["id"], "assignees");
    assert_eq!(issue_actions[4]["label"], "Assignees on issue #11");
    assert_eq!(issue_actions[5]["id"], "milestone");
    assert_eq!(issue_actions[5]["label"], "Milestone on issue #11");

    let log = fs::read_to_string(&fixture.log).unwrap();
    assert!(
        log.contains("pr list --state closed --limit 50"),
        "closed pr args: {log}"
    );
    assert!(
        log.contains("issue list --state closed --limit 50"),
        "closed issue args: {log}"
    );
    let cache_dir = fixture.data_dir.path().join("cache");
    let mut names: Vec<String> = fs::read_dir(&cache_dir)
        .unwrap()
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(
        names,
        [
            format!("{}-assignees.json", repo_key("repo")),
            format!("{}-closed-all.json", repo_key("repo")),
            format!("{}-labels.json", repo_key("repo")),
            format!("{}-milestones.json", repo_key("repo")),
        ]
    );

    // Settings round-trip: a second view keeps the closed mode and mine filter.
    let _mine = github::execute("mine", &action_params(&fixture, "mine", None)).unwrap();
    let mine_view = github::view("github", &github_origin(&fixture)).unwrap();
    assert_eq!(mine_view["toolbar"][0]["label"], "Closed");
    let log = fs::read_to_string(&fixture.log).unwrap();
    assert!(
        log.lines().any(|line| {
            line.starts_with("pr list --state closed") && line.contains("--author @me")
        }),
        "{log}"
    );
    assert!(
        log.lines().any(|line| {
            line.starts_with("issue list --state closed") && line.contains("--assignee @me")
        }),
        "{log}"
    );
}

#[test]
fn reopen_runs_gh_clears_cache_and_refreshes() {
    let _lock = env_lock();
    let fixture = fixture();
    let _closed_pr = EnvGuard::set("FAKE_GH_CLOSED_PR_OUT", closed_pr_payload());
    let _closed_issue = EnvGuard::set("FAKE_GH_CLOSED_ISSUE_OUT", closed_issue_payload());
    let mut mode = action_params(&fixture, "mode", None);
    mode["args"]["choice_id"] = json!("closed");
    github::execute("mode", &mode).unwrap();
    github::view("github", &github_origin(&fixture)).unwrap();

    let result =
        github::execute("reopen", &action_params(&fixture, "reopen", Some("pr-7"))).unwrap();
    assert_eq!(effect_types(&result), ["notice", "refresh"]);
    assert_eq!(result["effects"][0]["tone"], "ok");
    assert_eq!(result["effects"][0]["text"], "Reopened PR #7");
    assert_eq!(
        cache_file_names(&fixture),
        surviving_list_caches(),
        "reopen drops rows and labels but keeps candidate lists"
    );

    github::view("github", &github_origin(&fixture)).unwrap();
    let issue = github::execute(
        "reopen",
        &action_params(&fixture, "reopen", Some("issue-11")),
    )
    .unwrap();
    assert_eq!(effect_types(&issue), ["notice", "refresh"]);
    assert_eq!(issue["effects"][0]["text"], "Reopened issue #11");
    assert_eq!(cache_file_names(&fixture), surviving_list_caches());

    let log = fs::read_to_string(&fixture.log).unwrap();
    assert!(
        log.lines()
            .any(|line| line == "pr reopen 7 --repo=github.com/owner/repo"),
        "{log}"
    );
    assert!(
        log.lines()
            .any(|line| line == "issue reopen 11 --repo=github.com/owner/repo"),
        "{log}"
    );

    // Error notices are redacted.
    fs::write(&fixture.log, "").unwrap();
    github::view("github", &github_origin(&fixture)).unwrap();
    let _exit = EnvGuard::set("FAKE_GH_REOPEN_EXIT", "1");
    let _err = EnvGuard::set("FAKE_GH_REOPEN_ERR", "rejected ghp_REOPENSECRET");
    let failed =
        github::execute("reopen", &action_params(&fixture, "reopen", Some("pr-7"))).unwrap();
    assert_eq!(effect_types(&failed), ["notice"]);
    assert_eq!(failed["effects"][0]["tone"], "error");
    let text = failed["effects"][0]["text"].as_str().unwrap();
    assert!(text.contains("Reopen failed"), "{text}");
    assert!(!failed.to_string().contains("ghp_REOPENSECRET"));
}

#[test]
fn reopen_refuses_rows_not_in_the_closed_cache() {
    let _lock = env_lock();
    let fixture = fixture();
    let _pr = EnvGuard::set("FAKE_GH_PR_OUT", pr_payload());
    let _issue = EnvGuard::set("FAKE_GH_ISSUE_OUT", issue_payload());
    // Only the open view is cached.
    github::view("github", &github_origin(&fixture)).unwrap();
    fs::write(&fixture.log, "").unwrap();

    let result =
        github::execute("reopen", &action_params(&fixture, "reopen", Some("pr-1"))).unwrap();
    assert_eq!(effect_types(&result), ["notice"]);
    assert_eq!(result["effects"][0]["tone"], "warn");
    assert_eq!(
        result["effects"][0]["text"],
        "PR #1 is not in this repository's view; refresh and try again"
    );
    assert!(
        !fs::read_to_string(&fixture.log)
            .unwrap_or_default()
            .contains("pr reopen")
    );
}

#[test]
fn comment_creates_private_body_file_passes_path_and_removes_it() {
    let _lock = env_lock();
    let fixture = fixture();
    let _pr = EnvGuard::set("FAKE_GH_PR_OUT", pr_payload());
    let _issue = EnvGuard::set("FAKE_GH_ISSUE_OUT", issue_payload());
    github::view("github", &github_origin(&fixture)).unwrap();
    fs::write(&fixture.log, "").unwrap();

    let body_out = fixture.data_dir.path().join("body.out");
    let mode_out = fixture.data_dir.path().join("mode.out");
    let _body_guard = EnvGuard::set(
        "FAKE_GH_COMMENT_BODY_OUT",
        body_out.to_string_lossy().to_string(),
    );
    let _mode_guard = EnvGuard::set(
        "FAKE_GH_COMMENT_MODE_OUT",
        mode_out.to_string_lossy().to_string(),
    );
    let body = "hello `rm -rf` $(whoami)\nsecond line \"quoted\" ; | &";

    let mut params = action_params(&fixture, "comment", Some("pr-1"));
    params["args"]["input_value"] = json!(body);
    let result = github::execute("comment", &params).unwrap();
    assert_eq!(effect_types(&result), ["notice", "refresh"]);
    assert_eq!(result["effects"][0]["tone"], "ok");
    assert_eq!(result["effects"][0]["text"], "Commented on PR #1");
    assert_eq!(fs::read_to_string(&body_out).unwrap(), body);
    assert_eq!(fs::read_to_string(&mode_out).unwrap().trim(), "600");

    let log = fs::read_to_string(&fixture.log).unwrap();
    let line = log
        .lines()
        .find(|line| line.starts_with("pr comment "))
        .expect("pr comment invocation");
    assert!(line.contains("pr comment 1 --body-file "), "{line}");
    assert!(
        line.contains("--repo=github.com/owner/repo"),
        "repo pin: {line}"
    );
    assert!(!line.contains("--body "), "never inline body: {line}");
    let parts: Vec<&str> = line.split_whitespace().collect();
    let path = parts[parts.len() - 2];
    assert!(
        Path::new(path).starts_with(fixture.data_dir.path()),
        "tmpfile lives in plugin data dir: {path}"
    );
    assert!(!Path::new(path).exists(), "tmpfile removed after action");
    let leftovers: Vec<_> = fs::read_dir(fixture.data_dir.path())
        .unwrap()
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_name().to_string_lossy().starts_with("comment-"))
        .collect();
    assert!(leftovers.is_empty(), "no temp files left: {leftovers:?}");

    // Issue comments work the same way.
    let mut issue_params = action_params(&fixture, "comment", Some("issue-10"));
    issue_params["args"]["input_value"] = json!("thanks!");
    let issue = github::execute("comment", &issue_params).unwrap();
    assert_eq!(issue["effects"][0]["text"], "Commented on issue #10");
    assert_eq!(fs::read_to_string(&body_out).unwrap(), "thanks!");
    let log = fs::read_to_string(&fixture.log).unwrap();
    assert!(
        log.lines()
            .any(|line| line.starts_with("issue comment 10 --body-file ")),
        "{log}"
    );

    // Empty and whitespace-only bodies refuse without running gh.
    fs::write(&fixture.log, "").unwrap();
    for empty in ["", "   \n\t "] {
        let mut empty_params = action_params(&fixture, "comment", Some("pr-1"));
        empty_params["args"]["input_value"] = json!(empty);
        let refused = github::execute("comment", &empty_params).unwrap();
        assert_eq!(effect_types(&refused), ["notice"]);
        assert_eq!(refused["effects"][0]["tone"], "error");
        assert_eq!(refused["effects"][0]["text"], "Comment body is empty");
    }
    let no_input =
        github::execute("comment", &action_params(&fixture, "comment", Some("pr-1"))).unwrap();
    assert_eq!(no_input["effects"][0]["text"], "Comment body is empty");
    assert!(
        !fs::read_to_string(&fixture.log)
            .unwrap_or_default()
            .contains("comment")
    );

    // Failures redact stderr and still remove the temp file.
    let _exit = EnvGuard::set("FAKE_GH_COMMENT_EXIT", "1");
    let _err = EnvGuard::set("FAKE_GH_COMMENT_ERR", "rejected ghp_COMMENTSECRET");
    let mut fail_params = action_params(&fixture, "comment", Some("pr-1"));
    fail_params["args"]["input_value"] = json!(body);
    let failed = github::execute("comment", &fail_params).unwrap();
    assert_eq!(effect_types(&failed), ["notice"]);
    assert_eq!(failed["effects"][0]["tone"], "error");
    let text = failed["effects"][0]["text"].as_str().unwrap();
    assert!(text.contains("Comment failed"), "{text}");
    assert!(!failed.to_string().contains("ghp_COMMENTSECRET"));
    let leftovers: Vec<_> = fs::read_dir(fixture.data_dir.path())
        .unwrap()
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_name().to_string_lossy().starts_with("comment-"))
        .collect();
    assert!(
        leftovers.is_empty(),
        "failed comment leaves no temp file: {leftovers:?}"
    );
}

#[test]
fn review_validates_login_and_runs_gh_pr_edit() {
    let _lock = env_lock();
    let fixture = fixture();
    let _pr = EnvGuard::set("FAKE_GH_PR_OUT", pr_payload());
    let _issue = EnvGuard::set("FAKE_GH_ISSUE_OUT", issue_payload());
    github::view("github", &github_origin(&fixture)).unwrap();
    fs::write(&fixture.log, "").unwrap();

    let mut params = action_params(&fixture, "review", Some("pr-1"));
    params["args"]["input_value"] = json!("alice-1");
    let result = github::execute("review", &params).unwrap();
    assert_eq!(effect_types(&result), ["notice", "refresh"]);
    assert_eq!(result["effects"][0]["tone"], "ok");
    assert_eq!(
        result["effects"][0]["text"],
        "Requested review from alice-1"
    );
    let log = fs::read_to_string(&fixture.log).unwrap();
    assert!(
        log.lines()
            .any(|line| line == "pr edit 1 --add-reviewer alice-1 --repo=github.com/owner/repo"),
        "{log}"
    );

    fs::write(&fixture.log, "").unwrap();
    for bad in [
        "",
        "bad login",
        "alice;rm",
        "--admin",
        "-alice",
        "alice\n",
        "ali@ce",
    ] {
        let mut bad_params = action_params(&fixture, "review", Some("pr-1"));
        bad_params["args"]["input_value"] = json!(bad);
        let refused = github::execute("review", &bad_params).unwrap();
        assert_eq!(effect_types(&refused), ["notice"], "login {bad:?}");
        assert_eq!(refused["effects"][0]["tone"], "error", "login {bad:?}");
        assert!(
            refused["effects"][0]["text"]
                .as_str()
                .unwrap()
                .contains("valid GitHub login"),
            "login {bad:?}: {refused}"
        );
    }
    let issue = execute_review_with_input(&fixture, "issue-10", "alice");
    assert_eq!(issue["effects"][0]["tone"], "error");
    assert_eq!(
        issue["effects"][0]["text"],
        "Request review is only available for pull requests"
    );
    assert!(
        !fs::read_to_string(&fixture.log)
            .unwrap_or_default()
            .contains("pr edit"),
        "rejected review requests must not invoke gh pr edit"
    );
}

fn execute_review_with_input(fixture: &Fixture, row_id: &str, login: &str) -> Value {
    let mut params = action_params(fixture, "review", Some(row_id));
    params["args"]["input_value"] = json!(login);
    github::execute("review", &params).unwrap()
}

#[test]
fn reopen_comment_and_review_refuse_rows_from_another_repository() {
    let _lock = env_lock();
    let fixture = fixture();
    let _pr = EnvGuard::set("FAKE_GH_PR_OUT", pr_payload());
    let _issue = EnvGuard::set("FAKE_GH_ISSUE_OUT", issue_payload());
    let _closed_pr = EnvGuard::set("FAKE_GH_CLOSED_PR_OUT", closed_pr_payload());
    let _closed_issue = EnvGuard::set("FAKE_GH_CLOSED_ISSUE_OUT", closed_issue_payload());
    let params_a = view_params(
        &fixture,
        vec![remote("origin", "https://github.com/owner/repo-a.git")],
    );
    // Cache both the open and closed view for owner/repo-a only.
    github::view("github", &params_a).unwrap();
    let closed_pr_views = {
        let mut mode = json!({
            "command_id": "mode",
            "args": {
                "view_id": "github",
                "action_id": "mode",
                "choice_id": "closed",
                "context": {
                    "cwd": fixture.repo_root.path().to_string_lossy(),
                    "repo_root": fixture.repo_root.path().to_string_lossy(),
                    "remotes": [remote("origin", "https://github.com/owner/repo-a.git")],
                }
            }
        });
        mode["args"]["choice_id"] = json!("closed");
        github::execute("mode", &mode).unwrap()
    };
    assert_eq!(effect_types(&closed_pr_views), ["refresh"]);
    github::view("github", &params_a).unwrap();
    fs::write(&fixture.log, "").unwrap();

    let other = "https://github.com/owner/repo-b.git";
    let cases = [
        (
            "reopen",
            "pr-7",
            "alice",
            "PR #7 is not in this repository's view; refresh and try again",
        ),
        (
            "reopen",
            "issue-11",
            "alice",
            "Issue #11 is not in this repository's view; refresh and try again",
        ),
        (
            "comment",
            "pr-1",
            "hi",
            "PR #1 is not in this repository's view; refresh and try again",
        ),
        (
            "comment",
            "issue-10",
            "hi",
            "Issue #10 is not in this repository's view; refresh and try again",
        ),
        (
            "review",
            "pr-1",
            "alice",
            "PR #1 is not in this repository's view; refresh and try again",
        ),
    ];
    for (action, row_id, input, expected) in cases {
        let mut params = action_params_for_origin(&fixture, action, Some(row_id), other);
        params["args"]["input_value"] = json!(input);
        let result = github::execute(action, &params).unwrap();
        assert_eq!(
            effect_types(&result),
            ["notice"],
            "{action} {row_id}: {result}"
        );
        assert_eq!(
            result["effects"][0]["tone"], "warn",
            "{action} {row_id}: {result}"
        );
        assert_eq!(
            result["effects"][0]["text"], expected,
            "{action} {row_id}: {result}"
        );
    }
    let log = fs::read_to_string(&fixture.log).unwrap();
    for forbidden in [
        "pr reopen",
        "issue reopen",
        "pr comment",
        "issue comment",
        "pr edit",
    ] {
        assert!(
            !log.contains(forbidden),
            "{forbidden} ran for another repo: {log}"
        );
    }
}

#[test]
fn labels_action_adds_and_removes_labels_on_prs_and_issues() {
    let _lock = env_lock();
    let fixture = fixture();
    let _pr = EnvGuard::set("FAKE_GH_PR_OUT", pr_payload());
    let _issue = EnvGuard::set("FAKE_GH_ISSUE_OUT", issue_payload());
    let _closed_pr = EnvGuard::set("FAKE_GH_CLOSED_PR_OUT", closed_pr_payload());
    let _labels = EnvGuard::set("FAKE_GH_LABEL_OUT", LABEL_LIST_JSON);
    let argv_out = fixture.data_dir.path().join("argv.out");
    let _argv = EnvGuard::set("FAKE_GH_ARGV_OUT", argv_out.to_string_lossy().to_string());

    let view = github::view("github", &github_origin(&fixture)).unwrap();
    let picker = labels_action(row_by_id(&view, "pr-2"));
    assert_eq!(picker["label"], "Labels on PR #2");
    assert_eq!(picker["key"], "l");
    let choices = picker["choices"].as_array().unwrap();
    let offered: Vec<&str> = choices
        .iter()
        .map(|choice| choice["label"].as_str().unwrap())
        .collect();
    assert_eq!(
        offered,
        ["bad;rm", "bug", "help wanted", "size -- large", "triaged"]
    );
    for choice in choices {
        assert_eq!(choice["confirm"]["danger"], false, "{choice}");
        assert!(choice["subtitle"].is_null(), "{choice}");
    }
    let bug_choice = choice_by_label(picker, "bug");
    assert_eq!(bug_choice["confirm"]["title"], "Add label `bug` to PR #2?");
    assert_eq!(
        choice_by_label(picker, "help wanted")["confirm"]["title"],
        "Add label `help wanted` to PR #2?"
    );

    // Add a label to an open PR.
    let fresh = EnvGuard::set("FAKE_GH_VIEW_OUT", r#"{"labels":[]}"#);
    let mut params = action_params(&fixture, "labels", Some("pr-2"));
    params["args"]["choice_id"] = json!(bug_choice["id"]);
    fs::write(&argv_out, "").unwrap();
    fs::write(&fixture.log, "").unwrap();
    let result = github::execute("labels", &params).unwrap();
    assert_eq!(effect_types(&result), ["notice", "refresh"]);
    assert_eq!(result["effects"][0]["tone"], "ok");
    assert_eq!(result["effects"][0]["text"], "Added label `bug` to PR #2");
    assert_eq!(
        read_argv(&argv_out),
        [
            "pr",
            "edit",
            "2",
            "--add-label",
            "bug",
            "--repo=github.com/owner/repo"
        ]
    );
    let log = fs::read_to_string(&fixture.log).unwrap();
    assert!(
        log.lines()
            .any(|line| line == "pr edit 2 --add-label bug --repo=github.com/owner/repo"),
        "{log}"
    );
    assert!(!log.contains("label list"), "fresh cache was reused: {log}");
    assert_eq!(
        cache_file_names(&fixture),
        surviving_list_caches(),
        "label action drops rows and labels but keeps candidate lists"
    );
    drop(fresh);

    // Refresh in Issues mode: issue-10 already carries bug, so the picker
    // offers removal with the current subtitle.
    let mut mode = action_params(&fixture, "mode", None);
    mode["args"]["choice_id"] = json!("issues");
    github::execute("mode", &mode).unwrap();
    let view = github::view("github", &github_origin(&fixture)).unwrap();
    let picker = labels_action(row_by_id(&view, "issue-10"));
    assert_eq!(picker["label"], "Labels on issue #10");
    let current = choice_by_label(picker, "bug");
    assert_eq!(current["subtitle"], "current");
    assert_eq!(
        current["confirm"]["title"],
        "Remove label `bug` from issue #10?"
    );
    assert_eq!(current["confirm"]["danger"], false);
    let fresh = EnvGuard::set("FAKE_GH_VIEW_OUT", r#"{"labels":[{"name":"bug"}]}"#);
    let mut params = action_params(&fixture, "labels", Some("issue-10"));
    params["args"]["choice_id"] = json!(current["id"]);
    fs::write(&argv_out, "").unwrap();
    let result = github::execute("labels", &params).unwrap();
    assert_eq!(effect_types(&result), ["notice", "refresh"]);
    assert_eq!(
        result["effects"][0]["text"],
        "Removed label `bug` from issue #10"
    );
    assert_eq!(
        read_argv(&argv_out),
        [
            "issue",
            "edit",
            "10",
            "--remove-label",
            "bug",
            "--repo=github.com/owner/repo"
        ]
    );
    drop(fresh);

    // Spaces and `--` inside a label name pass as one argv element verbatim.
    let mut mode = action_params(&fixture, "mode", None);
    mode["args"]["choice_id"] = json!("prs");
    github::execute("mode", &mode).unwrap();
    let view = github::view("github", &github_origin(&fixture)).unwrap();
    let picker = labels_action(row_by_id(&view, "pr-2"));
    let spaced = choice_by_label(picker, "size -- large");
    let fresh = EnvGuard::set("FAKE_GH_VIEW_OUT", r#"{"labels":[]}"#);
    let mut params = action_params(&fixture, "labels", Some("pr-2"));
    params["args"]["choice_id"] = json!(spaced["id"]);
    fs::write(&argv_out, "").unwrap();
    let result = github::execute("labels", &params).unwrap();
    assert_eq!(effect_types(&result), ["notice", "refresh"]);
    assert_eq!(
        read_argv(&argv_out),
        [
            "pr",
            "edit",
            "2",
            "--add-label",
            "size -- large",
            "--repo=github.com/owner/repo"
        ]
    );
    drop(fresh);

    // Closed rows are label-editable too.
    let mut mode = action_params(&fixture, "mode", None);
    mode["args"]["choice_id"] = json!("closed");
    github::execute("mode", &mode).unwrap();
    let view = github::view("github", &github_origin(&fixture)).unwrap();
    let picker = labels_action(row_by_id(&view, "pr-7"));
    assert_eq!(picker["label"], "Labels on PR #7");
    let fresh = EnvGuard::set("FAKE_GH_VIEW_OUT", r#"{"labels":[]}"#);
    let mut params = action_params(&fixture, "labels", Some("pr-7"));
    params["args"]["choice_id"] = json!(choice_by_label(picker, "triaged")["id"]);
    fs::write(&argv_out, "").unwrap();
    let result = github::execute("labels", &params).unwrap();
    assert_eq!(effect_types(&result), ["notice", "refresh"]);
    assert_eq!(
        result["effects"][0]["text"],
        "Added label `triaged` to PR #7"
    );
    assert_eq!(
        read_argv(&argv_out),
        [
            "pr",
            "edit",
            "7",
            "--add-label",
            "triaged",
            "--repo=github.com/owner/repo"
        ]
    );
    drop(fresh);
}

#[test]
fn labels_action_refuses_free_text_uncached_rows_and_non_rows() {
    let _lock = env_lock();
    let fixture = fixture();
    let _pr = EnvGuard::set("FAKE_GH_PR_OUT", pr_payload());
    let _issue = EnvGuard::set("FAKE_GH_ISSUE_OUT", issue_payload());
    let _labels = EnvGuard::set("FAKE_GH_LABEL_OUT", LABEL_LIST_JSON);
    github::view("github", &github_origin(&fixture)).unwrap();
    fs::write(&fixture.log, "").unwrap();

    // A label-shaped choice that is not in the fetched list is refused.
    let mut params = action_params(&fixture, "labels", Some("pr-2"));
    params["args"]["choice_id"] = json!(label_choice_id("not-real"));
    let refused = github::execute("labels", &params).unwrap();
    assert_eq!(effect_types(&refused), ["notice"]);
    assert_eq!(refused["effects"][0]["tone"], "error");
    assert_eq!(
        refused["effects"][0]["text"],
        "That label is not in this repository's label list"
    );

    // Free text (and raw label names) never decode to a fetched label.
    for free in ["free text", "bug", "help wanted", "-dash", ""] {
        let mut params = action_params(&fixture, "labels", Some("pr-2"));
        params["args"]["choice_id"] = json!(free);
        let refused = github::execute("labels", &params).unwrap();
        assert_eq!(effect_types(&refused), ["notice"], "{free:?}");
        assert_eq!(refused["effects"][0]["tone"], "error", "{free:?}");
    }

    // Rows missing from every cache refuse with the row-not-in-view notice.
    let mut params = action_params(&fixture, "labels", Some("pr-999"));
    params["args"]["choice_id"] = json!(label_choice_id("bug"));
    let missing = github::execute("labels", &params).unwrap();
    assert_eq!(effect_types(&missing), ["notice"]);
    assert_eq!(missing["effects"][0]["tone"], "warn");
    assert_eq!(
        missing["effects"][0]["text"],
        "PR #999 is not in this repository's view; refresh and try again"
    );

    // Non-rows and malformed row ids are refused as unknown rows.
    for row_id in ["discussion-5", "pr-0", "pr-abc"] {
        let mut params = action_params(&fixture, "labels", Some(row_id));
        params["args"]["choice_id"] = json!(label_choice_id("bug"));
        let unknown = github::execute("labels", &params).unwrap();
        assert_eq!(effect_types(&unknown), ["notice"], "{row_id}");
        assert_eq!(unknown["effects"][0]["tone"], "error", "{row_id}");
        assert_eq!(unknown["effects"][0]["text"], "Unknown row", "{row_id}");
    }

    let log = fs::read_to_string(&fixture.log).unwrap();
    for forbidden in ["pr edit", "issue edit"] {
        assert!(
            !log.contains(forbidden),
            "{forbidden} ran for a refused label action: {log}"
        );
    }
}

#[test]
fn labels_action_uses_fresh_labels_and_refuses_opposite_confirm() {
    let _lock = env_lock();
    let fixture = fixture();
    let _labels = EnvGuard::set("FAKE_GH_LABEL_OUT", r#"[{"name":"bug"}]"#);
    let _issue = EnvGuard::set("FAKE_GH_ISSUE_OUT", "[]");

    // Stale open cache says PR #2 carries bug.
    let _pr = EnvGuard::set("FAKE_GH_PR_OUT", single_pr_payload(2, &["bug"]));
    github::view("github", &github_origin(&fixture)).unwrap();

    // Fresh closed view says PR #2 is unlabeled, so the confirm says Add.
    let _closed = EnvGuard::set("FAKE_GH_CLOSED_PR_OUT", single_pr_payload(2, &[]));
    let mut mode = action_params(&fixture, "mode", None);
    mode["args"]["choice_id"] = json!("closed");
    github::execute("mode", &mode).unwrap();
    let view = github::view("github", &github_origin(&fixture)).unwrap();
    let picker = labels_action(row_by_id(&view, "pr-2"));
    let add = choice_by_label(picker, "bug");
    assert_eq!(add["confirm"]["title"], "Add label `bug` to PR #2?");
    assert!(add["subtitle"].is_null());

    // Fresh item state says not labeled: execute --add-label, not a stale
    // cache-driven removal.
    let _fresh = EnvGuard::set("FAKE_GH_VIEW_OUT", r#"{"labels":[]}"#);
    let argv_out = fixture.data_dir.path().join("argv.out");
    let _argv = EnvGuard::set("FAKE_GH_ARGV_OUT", argv_out.to_string_lossy().to_string());
    fs::write(&fixture.log, "").unwrap();
    let mut params = action_params(&fixture, "labels", Some("pr-2"));
    params["args"]["choice_id"] = json!(add["id"]);
    let result = github::execute("labels", &params).unwrap();
    assert_eq!(effect_types(&result), ["notice", "refresh"]);
    assert_eq!(result["effects"][0]["tone"], "ok");
    assert_eq!(result["effects"][0]["text"], "Added label `bug` to PR #2");
    assert_eq!(
        read_argv(&argv_out),
        [
            "pr",
            "edit",
            "2",
            "--add-label",
            "bug",
            "--repo=github.com/owner/repo"
        ]
    );
    let log = fs::read_to_string(&fixture.log).unwrap();
    assert!(
        log.lines()
            .any(|line| line == "pr view 2 --json labels --repo=github.com/owner/repo"),
        "{log}"
    );

    // Same stale setup, but the confirm said Remove while fresh state says
    // the label is not on the item: refuse instead of toggling the wrong way.
    let mut mode = action_params(&fixture, "mode", None);
    mode["args"]["choice_id"] = json!("prs");
    github::execute("mode", &mode).unwrap();
    github::view("github", &github_origin(&fixture)).unwrap();
    let _closed = EnvGuard::set("FAKE_GH_CLOSED_PR_OUT", single_pr_payload(2, &["bug"]));
    let mut mode = action_params(&fixture, "mode", None);
    mode["args"]["choice_id"] = json!("closed");
    github::execute("mode", &mode).unwrap();
    let view = github::view("github", &github_origin(&fixture)).unwrap();
    let picker = labels_action(row_by_id(&view, "pr-2"));
    let remove = choice_by_label(picker, "bug");
    assert_eq!(remove["subtitle"], "current");
    assert_eq!(remove["confirm"]["title"], "Remove label `bug` from PR #2?");
    fs::write(&fixture.log, "").unwrap();
    let mut params = action_params(&fixture, "labels", Some("pr-2"));
    params["args"]["choice_id"] = json!(remove["id"]);
    let refused = github::execute("labels", &params).unwrap();
    assert_eq!(effect_types(&refused), ["notice"]);
    assert_eq!(refused["effects"][0]["tone"], "warn");
    assert_eq!(
        refused["effects"][0]["text"],
        "The labels on PR #2 changed; refresh and try again"
    );
    let log = fs::read_to_string(&fixture.log).unwrap();
    assert!(!log.contains("pr edit"), "{log}");
}

#[test]
fn labels_action_refuses_when_fresh_label_fetch_fails() {
    let _lock = env_lock();
    let fixture = fixture();
    let _pr = EnvGuard::set("FAKE_GH_PR_OUT", single_pr_payload(2, &[]));
    let _issue = EnvGuard::set("FAKE_GH_ISSUE_OUT", "[]");
    let _labels = EnvGuard::set("FAKE_GH_LABEL_OUT", r#"[{"name":"bug"}]"#);
    let view = github::view("github", &github_origin(&fixture)).unwrap();
    let picker = labels_action(row_by_id(&view, "pr-2"));
    let add = choice_by_label(picker, "bug");

    let _exit = EnvGuard::set("FAKE_GH_VIEW_EXIT", "1");
    let _err = EnvGuard::set("FAKE_GH_VIEW_ERR", "denied ghp_VIEWSECRET");
    fs::write(&fixture.log, "").unwrap();
    let mut params = action_params(&fixture, "labels", Some("pr-2"));
    params["args"]["choice_id"] = json!(add["id"]);
    let refused = github::execute("labels", &params).unwrap();
    assert_eq!(effect_types(&refused), ["notice"]);
    assert_eq!(refused["effects"][0]["tone"], "error");
    assert_eq!(
        refused["effects"][0]["text"],
        "Could not verify the labels on PR #2; try again"
    );
    assert!(!refused.to_string().contains("ghp_VIEWSECRET"));
    let log = fs::read_to_string(&fixture.log).unwrap();
    assert!(!log.contains("pr edit"), "{log}");
}

#[test]
fn labels_picker_orders_current_labels_first_and_caps_at_fifty() {
    let _lock = env_lock();
    let fixture = fixture();
    let names: Vec<String> = (0..60).map(|index| format!("l{index:02}")).collect();
    let labels_json: String = json!(
        names
            .iter()
            .map(|name| json!({ "name": name }))
            .collect::<Vec<_>>()
    )
    .to_string();
    let _labels = EnvGuard::set("FAKE_GH_LABEL_OUT", labels_json);
    let _pr = EnvGuard::set("FAKE_GH_PR_OUT", "[]");
    let _issue = EnvGuard::set("FAKE_GH_ISSUE_OUT", single_issue_payload(10, &["l42"]));
    let mut mode = action_params(&fixture, "mode", None);
    mode["args"]["choice_id"] = json!("issues");
    github::execute("mode", &mode).unwrap();
    let view = github::view("github", &github_origin(&fixture)).unwrap();
    let picker = labels_action(row_by_id(&view, "issue-10"));
    let choices = picker["choices"].as_array().unwrap();
    assert_eq!(choices.len(), 50);
    assert_eq!(choices[0]["label"], "l42");
    assert_eq!(choices[0]["subtitle"], "current");
    assert_eq!(choices[1]["label"], "l00");
    assert_eq!(choices[49]["label"], "l49");
    assert!(
        choices
            .iter()
            .all(|choice| is_valid_view_id(choice["id"].as_str().unwrap()))
    );
}

#[test]
fn labels_picker_accepts_github_label_charset() {
    let _lock = env_lock();
    let fixture = fixture();
    let hundred = "a".repeat(100);
    let too_long = "a".repeat(101);
    let labels_json = json!([
        { "name": "area: cli" },
        { "name": "-leading" },
        { "name": "zero\u{200B}width" },
        { "name": "bell\u{0007}char" },
        { "name": hundred },
        { "name": too_long }
    ])
    .to_string();
    let _labels = EnvGuard::set("FAKE_GH_LABEL_OUT", labels_json);
    let _pr = EnvGuard::set("FAKE_GH_PR_OUT", single_pr_payload(2, &[]));
    let _issue = EnvGuard::set("FAKE_GH_ISSUE_OUT", "[]");
    let view = github::view("github", &github_origin(&fixture)).unwrap();
    let picker = labels_action(row_by_id(&view, "pr-2"));
    let offered: Vec<&str> = picker["choices"]
        .as_array()
        .unwrap()
        .iter()
        .map(|choice| choice["label"].as_str().unwrap())
        .collect();
    assert_eq!(offered, [hundred.as_str(), "area: cli"]);
    for choice in picker["choices"].as_array().unwrap() {
        assert!(is_valid_view_id(choice["id"].as_str().unwrap()));
    }

    // `area: cli` is pickable and reaches gh as one argv element.
    let _fresh = EnvGuard::set("FAKE_GH_VIEW_OUT", r#"{"labels":[]}"#);
    let argv_out = fixture.data_dir.path().join("argv.out");
    let _argv = EnvGuard::set("FAKE_GH_ARGV_OUT", argv_out.to_string_lossy().to_string());
    let mut params = action_params(&fixture, "labels", Some("pr-2"));
    params["args"]["choice_id"] = json!(choice_by_label(picker, "area: cli")["id"]);
    let result = github::execute("labels", &params).unwrap();
    assert_eq!(
        result["effects"][0]["text"],
        "Added label `area: cli` to PR #2"
    );
    assert_eq!(
        read_argv(&argv_out),
        [
            "pr",
            "edit",
            "2",
            "--add-label",
            "area: cli",
            "--repo=github.com/owner/repo"
        ]
    );

    // The 100-char label is pickable and accepted too.
    let view = github::view("github", &github_origin(&fixture)).unwrap();
    let picker = labels_action(row_by_id(&view, "pr-2"));
    fs::write(&argv_out, "").unwrap();
    let mut params = action_params(&fixture, "labels", Some("pr-2"));
    params["args"]["choice_id"] = json!(choice_by_label(picker, &hundred)["id"]);
    let result = github::execute("labels", &params).unwrap();
    assert_eq!(
        result["effects"][0]["text"],
        format!("Added label `{hundred}` to PR #2")
    );
    assert_eq!(
        read_argv(&argv_out),
        [
            "pr",
            "edit",
            "2",
            "--add-label",
            hundred.as_str(),
            "--repo=github.com/owner/repo"
        ]
    );
}

#[test]
fn labels_cache_ttl_refetch_and_fetch_failure_notice() {
    let _lock = env_lock();
    let fixture = fixture();
    let _pr = EnvGuard::set("FAKE_GH_PR_OUT", pr_payload());
    let _issue = EnvGuard::set("FAKE_GH_ISSUE_OUT", issue_payload());
    let _labels = EnvGuard::set(
        "FAKE_GH_LABEL_OUT",
        r#"[{"name":"bug"},{"name":"help wanted"}]"#,
    );
    github::view("github", &github_origin(&fixture)).unwrap();
    let log = fs::read_to_string(&fixture.log).unwrap();
    let label_calls = |log: &str| {
        log.lines()
            .filter(|line| line.starts_with("label list "))
            .count()
    };
    assert_eq!(label_calls(&log), 1, "{log}");
    assert!(
        log.lines().any(|line| {
            line == "label list --limit 200 --json name --repo=github.com/owner/repo"
        }),
        "{log}"
    );
    let labels_file = fixture
        .data_dir
        .path()
        .join("cache")
        .join(format!("{}-labels.json", repo_key("repo")));
    assert!(labels_file.exists());

    // A fresh cached list is reused without another gh call.
    fs::write(&fixture.log, "").unwrap();
    let view = github::view("github", &github_origin(&fixture)).unwrap();
    let picker = labels_action(row_by_id(&view, "pr-2"));
    let offered: Vec<&str> = picker["choices"]
        .as_array()
        .unwrap()
        .iter()
        .map(|choice| choice["label"].as_str().unwrap())
        .collect();
    assert_eq!(offered, ["bug", "help wanted"]);
    let log = fs::read_to_string(&fixture.log).unwrap();
    assert_eq!(label_calls(&log), 0, "{log}");

    // An expired list is refetched.
    let mut cache: Value =
        serde_json::from_str(&fs::read_to_string(&labels_file).unwrap()).unwrap();
    cache["fetched_at"] = json!(0);
    fs::write(&labels_file, cache.to_string()).unwrap();
    fs::write(&fixture.log, "").unwrap();
    github::view("github", &github_origin(&fixture)).unwrap();
    let log = fs::read_to_string(&fixture.log).unwrap();
    assert_eq!(label_calls(&log), 1, "{log}");

    // A dropped list is refetched.
    fs::remove_file(&labels_file).unwrap();
    fs::write(&fixture.log, "").unwrap();
    github::view("github", &github_origin(&fixture)).unwrap();
    let log = fs::read_to_string(&fixture.log).unwrap();
    assert_eq!(label_calls(&log), 1, "{log}");

    // Fetch failure keeps the view working without a picker; the action
    // refuses with a redacted notice and never runs gh pr edit.
    fs::remove_file(&labels_file).unwrap();
    let _exit = EnvGuard::set("FAKE_GH_LABEL_EXIT", "1");
    let _err = EnvGuard::set("FAKE_GH_LABEL_ERR", "denied ghp_LABELSECRET");
    fs::write(&fixture.log, "").unwrap();
    let view = github::view("github", &github_origin(&fixture)).unwrap();
    let picker = labels_action(row_by_id(&view, "pr-2"));
    assert!(picker.get("choices").is_none(), "{picker}");
    let mut params = action_params(&fixture, "labels", Some("pr-2"));
    params["args"]["choice_id"] = json!(label_choice_id("bug"));
    let refused = github::execute("labels", &params).unwrap();
    assert_eq!(effect_types(&refused), ["notice"]);
    assert_eq!(refused["effects"][0]["tone"], "error");
    let text = refused["effects"][0]["text"].as_str().unwrap();
    assert!(text.contains("Could not load labels"), "{text}");
    assert!(
        !refused.to_string().contains("ghp_LABELSECRET"),
        "{refused}"
    );
    let log = fs::read_to_string(&fixture.log).unwrap();
    assert!(!log.contains("pr edit"), "{log}");
}

#[test]
fn badges_order_status_milestone_assignees_then_labels() {
    let _lock = env_lock();
    let fixture = fixture();
    let prs = json!([{
        "number": 5,
        "title": "People and labels",
        "author": { "login": "alice" },
        "headRefName": "feat/people",
        "baseRefName": "main",
        "isDraft": true,
        "reviewDecision": "APPROVED",
        "statusCheckRollup": [
            { "conclusion": "SUCCESS", "status": "COMPLETED" }
        ],
        "labels": [{ "name": "bug" }, { "name": "docs" }],
        "assignees": [
            { "login": "alice" },
            { "login": "bob" },
            { "login": "carol" },
            { "login": "dave" }
        ],
        "milestone": { "title": "v1.0" },
        "updatedAt": ago_rfc3339(1, 0),
        "url": "https://github.com/owner/repo/pull/5",
        "headRefOid": "abc123",
        "mergeable": "CONFLICTING"
    }])
    .to_string();
    let _pr = EnvGuard::set("FAKE_GH_PR_OUT", prs);
    let _issue = EnvGuard::set(
        "FAKE_GH_ISSUE_OUT",
        single_issue_with_people(10, &["bug"], &["alice"], Some("v2.0")),
    );

    let view = github::view("github", &github_origin(&fixture)).unwrap();
    let row = row_by_id(&view, "pr-5");
    assert_eq!(
        badge_texts(row),
        [
            "Draft",
            "Approved",
            "Checks passed",
            "Conflicts",
            "milestone: v1.0",
            "@alice",
            "@bob",
            "@carol",
            "+1",
            "bug",
            "docs"
        ]
    );
    let badges = row["badges"].as_array().unwrap();
    for badge in &badges[4..9] {
        assert_eq!(badge["tone"], "accent", "{badge}");
    }

    let mut mode = action_params(&fixture, "mode", None);
    mode["args"]["choice_id"] = json!("issues");
    github::execute("mode", &mode).unwrap();
    let view = github::view("github", &github_origin(&fixture)).unwrap();
    let row = row_by_id(&view, "issue-10");
    assert_eq!(badge_texts(row), ["milestone: v2.0", "@alice", "bug"]);
    let badges = row["badges"].as_array().unwrap();
    assert_eq!(badges[0]["tone"], "accent");
    assert_eq!(badges[1]["tone"], "accent");

    let log = fs::read_to_string(&fixture.log).unwrap();
    assert!(
        log.contains("--json number,title,author,headRefName,baseRefName,isDraft,reviewDecision,statusCheckRollup,labels,updatedAt,url,headRefOid,mergeable,assignees,milestone"),
        "{log}"
    );
    assert!(
        log.contains("--json number,title,author,labels,assignees,updatedAt,url,milestone"),
        "{log}"
    );
}

#[test]
fn view_bounds_large_closed_response_and_keeps_current_choices() {
    let _lock = env_lock();
    let fixture = fixture();
    let repo_labels: Vec<Value> = (0..50)
        .map(|index| json!({ "name": format!("label-{index:02}") }))
        .collect();
    let repo_assignees: Vec<Value> = (0..50)
        .map(|index| json!({ "login": format!("user-{index:02}") }))
        .collect();
    let repo_milestones: Vec<Value> = (0..30)
        .map(|index| json!({ "title": format!("milestone-{index:02}"), "state": "open" }))
        .collect();
    let closed_prs: Vec<Value> = (1..=50)
        .map(|number| {
            json!({
                "number": number,
                "title": format!("Closed PR {number}"),
                "author": { "login": "alice" },
                "headRefName": "fix/closed",
                "baseRefName": "main",
                "isDraft": false,
                "reviewDecision": "",
                "statusCheckRollup": [],
                "labels": [{ "name": "label-00" }, { "name": "label-01" }],
                "assignees": [{ "login": "user-00" }, { "login": "user-01" }],
                "milestone": { "title": if number % 2 == 0 { "milestone-00" } else { "carried-old" } },
                "updatedAt": ago_rfc3339(0, 1),
                "url": format!("https://github.com/owner/repo/pull/{number}"),
                "headRefOid": "abc123",
                "mergeable": "UNKNOWN"
            })
        })
        .collect();
    let closed_issues: Vec<Value> = (51..=100)
        .map(|number| {
            json!({
                "number": number,
                "title": format!("Closed issue {number}"),
                "author": { "login": "erin" },
                "labels": [{ "name": "label-00" }, { "name": "label-01" }],
                "assignees": [{ "login": "user-00" }, { "login": "user-01" }],
                "milestone": { "title": if number % 2 == 0 { "milestone-00" } else { "carried-old" } },
                "updatedAt": ago_rfc3339(0, 2),
                "url": format!("https://github.com/owner/repo/issues/{number}")
            })
        })
        .collect();
    let _closed_pr = EnvGuard::set(
        "FAKE_GH_CLOSED_PR_OUT",
        Value::Array(closed_prs).to_string(),
    );
    let _closed_issue = EnvGuard::set(
        "FAKE_GH_CLOSED_ISSUE_OUT",
        Value::Array(closed_issues).to_string(),
    );
    let _labels = EnvGuard::set("FAKE_GH_LABEL_OUT", Value::Array(repo_labels).to_string());
    let _assignees = EnvGuard::set(
        "FAKE_GH_ASSIGNEES_OUT",
        Value::Array(repo_assignees).to_string(),
    );
    let _milestones = EnvGuard::set(
        "FAKE_GH_MILESTONES_OUT",
        Value::Array(repo_milestones).to_string(),
    );
    let mut mode = action_params(&fixture, "mode", None);
    mode["args"]["choice_id"] = json!("closed");
    github::execute("mode", &mode).unwrap();

    let view = github::view("github", &github_origin(&fixture)).unwrap();
    let serialized = serde_json::to_string(&view).unwrap();
    assert!(
        serialized.len() <= 850_000,
        "serialized view exceeded budget: {}",
        serialized.len()
    );
    assert!(serialized.len() < MAX_MESSAGE_BYTES, "{}", serialized.len());

    let rows: Vec<&Value> = view["groups"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|group| group["rows"].as_array().unwrap())
        .collect();
    assert_eq!(rows.len(), 100);
    for row in rows {
        let labels = labels_action(row);
        let label_choices = labels["choices"].as_array().unwrap();
        assert_eq!(label_choices[0]["subtitle"], "current", "{row}");
        assert!(
            label_choices[0]["id"].as_str().unwrap().starts_with("r:"),
            "{row}"
        );
        assert!(
            label_choices
                .iter()
                .any(|choice| choice["subtitle"].is_null()),
            "non-current labels still offered on {}",
            row["id"]
        );

        let assignees = assignees_action(row);
        let assignee_choices = assignees["choices"].as_array().unwrap();
        let current_assignees = assignee_choices
            .iter()
            .filter(|choice| choice["subtitle"] == "current")
            .count();
        assert_eq!(current_assignees, 2, "{row}");
        assert!(
            assignee_choices
                .iter()
                .any(|choice| choice["subtitle"].is_null()),
            "non-current assignees still offered on {}",
            row["id"]
        );

        let milestone = milestone_action(row);
        let milestone_choices = milestone["choices"].as_array().unwrap();
        assert_eq!(milestone_choices[0]["subtitle"], "current", "{row}");
        assert!(
            milestone_choices[0]["id"]
                .as_str()
                .unwrap()
                .starts_with("c:"),
            "{row}"
        );
        assert!(
            milestone_choices
                .iter()
                .any(|choice| choice["subtitle"].is_null()),
            "non-current milestones still offered on {}",
            row["id"]
        );
    }

    // A small view still offers the whole list.
    fs::remove_dir_all(fixture.data_dir.path().join("cache")).unwrap();
    let _closed_pr = EnvGuard::remove("FAKE_GH_CLOSED_PR_OUT");
    let _closed_issue = EnvGuard::remove("FAKE_GH_CLOSED_ISSUE_OUT");
    let _pr = EnvGuard::set("FAKE_GH_PR_OUT", single_pr_payload(2, &["label-00"]));
    let small_labels: Vec<Value> = (0..5)
        .map(|index| json!({ "name": format!("small-{index}") }))
        .collect();
    let _labels = EnvGuard::set("FAKE_GH_LABEL_OUT", Value::Array(small_labels).to_string());
    let mut mode = action_params(&fixture, "mode", None);
    mode["args"]["choice_id"] = json!("prs");
    github::execute("mode", &mode).unwrap();
    let view = github::view("github", &github_origin(&fixture)).unwrap();
    let labels = labels_action(row_by_id(&view, "pr-2"));
    let offered: Vec<&str> = labels["choices"]
        .as_array()
        .unwrap()
        .iter()
        .map(|choice| choice["label"].as_str().unwrap())
        .collect();
    assert_eq!(
        offered,
        ["small-0", "small-1", "small-2", "small-3", "small-4"]
    );
}

fn test_pr_value(
    number: u64,
    title: &str,
    labels: &[&str],
    assignees: &[&str],
    milestone: Option<&str>,
) -> Value {
    json!({
        "number": number,
        "title": title,
        "author": { "login": "alice" },
        "headRefName": "feat/cjk",
        "baseRefName": "main",
        "isDraft": true,
        "reviewDecision": "APPROVED",
        "statusCheckRollup": [{ "conclusion": "SUCCESS", "status": "COMPLETED" }],
        "labels": labels.iter().map(|name| json!({ "name": name })).collect::<Vec<_>>(),
        "assignees": assignees.iter().map(|login| json!({ "login": login })).collect::<Vec<_>>(),
        "milestone": milestone.map(|title| json!({ "title": title })).unwrap_or(Value::Null),
        "updatedAt": ago_rfc3339(0, 1),
        "url": format!("https://github.com/owner/repo/pull/{number}"),
        "headRefOid": "abc123",
        "mergeable": "CONFLICTING"
    })
}

fn test_issue_value(
    number: u64,
    title: &str,
    labels: &[&str],
    assignees: &[&str],
    milestone: Option<&str>,
) -> Value {
    json!({
        "number": number,
        "title": title,
        "author": { "login": "erin" },
        "labels": labels.iter().map(|name| json!({ "name": name })).collect::<Vec<_>>(),
        "assignees": assignees.iter().map(|login| json!({ "login": login })).collect::<Vec<_>>(),
        "milestone": milestone.map(|title| json!({ "title": title })).unwrap_or(Value::Null),
        "updatedAt": ago_rfc3339(0, 2),
        "url": format!("https://github.com/owner/repo/issues/{number}")
    })
}

fn set_repo_people_lists(
    labels: &[String],
    assignees: &[String],
    milestones: &[String],
) -> Vec<EnvGuard> {
    let label_values: Vec<Value> = labels.iter().map(|name| json!({ "name": name })).collect();
    let assignee_values: Vec<Value> = assignees
        .iter()
        .map(|login| json!({ "login": login }))
        .collect();
    let milestone_values: Vec<Value> = milestones
        .iter()
        .map(|title| json!({ "title": title, "state": "open" }))
        .collect();
    vec![
        EnvGuard::set("FAKE_GH_LABEL_OUT", Value::Array(label_values).to_string()),
        EnvGuard::set(
            "FAKE_GH_ASSIGNEES_OUT",
            Value::Array(assignee_values).to_string(),
        ),
        EnvGuard::set(
            "FAKE_GH_MILESTONES_OUT",
            Value::Array(milestone_values).to_string(),
        ),
    ]
}

fn switch_mode(fixture: &Fixture, mode: &str) {
    let mut params = action_params(fixture, "mode", None);
    params["args"]["choice_id"] = json!(mode);
    github::execute("mode", &params).unwrap();
}

fn assert_view_within_budget(view: &Value) {
    let serialized = serde_json::to_string(view).unwrap();
    assert!(
        serialized.len() <= 850_000,
        "serialized view exceeded budget: {}",
        serialized.len()
    );
    assert!(serialized.len() < MAX_MESSAGE_BYTES, "{}", serialized.len());
    for group in view["groups"].as_array().unwrap() {
        for row in group["rows"].as_array().unwrap() {
            for action in row["actions"].as_array().unwrap() {
                if let Some(choices) = action.get("choices") {
                    let choices = choices.as_array().unwrap();
                    assert!(
                        !choices.is_empty(),
                        "empty choices array on {} action {}",
                        row["id"],
                        action["id"]
                    );
                    for choice in choices {
                        let id = choice["id"].as_str().unwrap();
                        assert!(is_valid_view_id(id), "invalid choice id {id}");
                    }
                }
            }
        }
    }
}

fn cjk_label_names(count: usize) -> Vec<String> {
    (0..count)
        .map(|index| format!("ラベル{index:02}{}", "界".repeat(60)))
        .collect()
}

fn cjk_milestone_titles(count: usize) -> Vec<String> {
    (0..count)
        .map(|index| format!("マイルストーン{index:02}{}", "界".repeat(60)))
        .collect()
}

fn plain_assignees(count: usize) -> Vec<String> {
    (0..count).map(|index| format!("user-{index:02}")).collect()
}

fn worst_case_cjk_rows(
    count: u64,
    cjk_title: &str,
    labels: &[String],
    assignees: &[String],
    milestones: &[String],
) -> (Vec<Value>, Vec<Value>) {
    let current_labels: Vec<&str> = labels.iter().take(3).map(String::as_str).collect();
    let current_assignees: Vec<&str> = assignees.iter().take(2).map(String::as_str).collect();
    let current_milestone = milestones.first().map(String::as_str);
    let prs = (1..=count)
        .map(|number| {
            test_pr_value(
                number,
                cjk_title,
                &current_labels,
                &current_assignees,
                current_milestone,
            )
        })
        .collect();
    let issues = (count + 1..=count * 2)
        .map(|number| {
            test_issue_value(
                number,
                cjk_title,
                &current_labels,
                &current_assignees,
                current_milestone,
            )
        })
        .collect();
    (prs, issues)
}

#[test]
fn view_bounds_worst_case_cjk_open_rows() {
    let _lock = env_lock();
    let fixture = fixture();
    let title = "界".repeat(256);
    let labels = cjk_label_names(50);
    let assignees = plain_assignees(50);
    let milestones = cjk_milestone_titles(30);
    let (prs, _issues) = worst_case_cjk_rows(50, &title, &labels, &assignees, &milestones);
    let _pr = payload_file_env(
        &fixture,
        "FAKE_GH_PR_OUT_FILE",
        "open-cjk-prs.json",
        Value::Array(prs).to_string(),
    );
    let _issue = EnvGuard::set("FAKE_GH_ISSUE_OUT", "[]");
    let _lists = set_repo_people_lists(&labels, &assignees, &milestones);

    let view = github::view("github", &github_origin(&fixture)).unwrap();
    assert_view_within_budget(&view);
    let rows = view["groups"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|group| group["rows"].as_array().unwrap())
        .count();
    assert_eq!(rows, 50);
}

#[test]
fn view_bounds_worst_case_cjk_closed_rows() {
    let _lock = env_lock();
    let fixture = fixture();
    let title = "界".repeat(256);
    let labels = cjk_label_names(50);
    let assignees = plain_assignees(50);
    let milestones = cjk_milestone_titles(30);
    let (prs, issues) = worst_case_cjk_rows(50, &title, &labels, &assignees, &milestones);
    let _closed_pr = payload_file_env(
        &fixture,
        "FAKE_GH_CLOSED_PR_OUT_FILE",
        "closed-cjk-prs.json",
        Value::Array(prs).to_string(),
    );
    let _closed_issue = payload_file_env(
        &fixture,
        "FAKE_GH_CLOSED_ISSUE_OUT_FILE",
        "closed-cjk-issues.json",
        Value::Array(issues).to_string(),
    );
    let _lists = set_repo_people_lists(&labels, &assignees, &milestones);
    switch_mode(&fixture, "closed");

    let view = github::view("github", &github_origin(&fixture)).unwrap();
    assert_view_within_budget(&view);
    let rows = view["groups"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|group| group["rows"].as_array().unwrap())
        .count();
    assert_eq!(rows, 100);
}

#[test]
fn hard_post_pass_bounds_underestimated_cjk_rows() {
    let _lock = env_lock();
    let fixture = fixture();
    let cjk = "𠀀";
    let title = cjk.repeat(256);
    let labels: Vec<String> = (0..50)
        .map(|index| format!("{index:02}{}", cjk.repeat(98)))
        .collect();
    let assignees = plain_assignees(50);
    let milestones: Vec<String> = (0..30)
        .map(|index| format!("{index:02}{}", cjk.repeat(190)))
        .collect();
    let (prs, issues) = worst_case_cjk_rows(50, &title, &labels, &assignees, &milestones);
    let _closed_pr = payload_file_env(
        &fixture,
        "FAKE_GH_CLOSED_PR_OUT_FILE",
        "hard-post-prs.json",
        Value::Array(prs).to_string(),
    );
    let _closed_issue = payload_file_env(
        &fixture,
        "FAKE_GH_CLOSED_ISSUE_OUT_FILE",
        "hard-post-issues.json",
        Value::Array(issues).to_string(),
    );
    let _lists = set_repo_people_lists(&labels, &assignees, &milestones);
    switch_mode(&fixture, "closed");

    let view = github::view("github", &github_origin(&fixture)).unwrap();
    assert_view_within_budget(&view);
    let rows: Vec<&Value> = view["groups"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|group| group["rows"].as_array().unwrap())
        .collect();
    assert_eq!(rows.len(), 100);
    assert!(
        rows.iter()
            .any(|row| labels_action(row).get("choices").is_some()
                || assignees_action(row).get("choices").is_some()
                || milestone_action(row).get("choices").is_some()),
        "all choices were dropped"
    );
}

fn assert_row_string_caps(row: &Value) {
    let title = row["title"].as_str().unwrap();
    assert!(
        title.chars().count() <= 300,
        "row title not truncated ({} chars): {}",
        title.chars().count(),
        row["id"]
    );
    if let Some(subtitle) = row["subtitle"].as_str() {
        assert!(
            subtitle.chars().count() <= 200,
            "row subtitle not truncated ({} chars): {}",
            subtitle.chars().count(),
            row["id"]
        );
    }
    if let Some(badges) = row["badges"].as_array() {
        assert!(badges.len() <= 12, "too many badges: {}", row["id"]);
        for badge in badges {
            let text = badge["text"].as_str().unwrap();
            assert!(
                text.chars().count() <= 200,
                "badge text not truncated ({} chars): {}",
                text.chars().count(),
                row["id"]
            );
        }
    }
    for action in row["actions"].as_array().unwrap() {
        if let Some(label) = action["label"].as_str() {
            assert!(label.chars().count() <= 200, "{}", row["id"]);
        }
        if let Some(confirm_title) = action["confirm"]["title"].as_str() {
            assert!(
                confirm_title.chars().count() <= 300,
                "action confirm title not truncated ({} chars): {}",
                confirm_title.chars().count(),
                row["id"]
            );
        }
        if let Some(detail) = action["confirm"]["detail"].as_str() {
            assert!(detail.chars().count() <= 200, "{}", row["id"]);
        }
        if let Some(choices) = action.get("choices").and_then(Value::as_array) {
            for choice in choices {
                if let Some(label) = choice["label"].as_str() {
                    assert!(
                        label.chars().count() <= 200,
                        "choice label not truncated ({} chars): {}",
                        label.chars().count(),
                        row["id"]
                    );
                }
                if let Some(subtitle) = choice["subtitle"].as_str() {
                    assert!(subtitle.chars().count() <= 200, "{}", row["id"]);
                }
                if let Some(confirm_title) = choice["confirm"]["title"].as_str() {
                    assert!(
                        confirm_title.chars().count() <= 300,
                        "choice confirm title not truncated ({} chars): {}",
                        confirm_title.chars().count(),
                        row["id"]
                    );
                }
            }
        }
    }
}

#[test]
fn view_truncates_four_thousand_char_cjk_titles_open_rows() {
    let _lock = env_lock();
    let fixture = fixture();
    let title = "界".repeat(4000);
    let labels = cjk_label_names(50);
    let assignees = plain_assignees(50);
    let milestones = cjk_milestone_titles(30);
    let prs: Vec<Value> = (1..=50)
        .map(|number| test_pr_value(number, &title, &[], &[], None))
        .collect();
    let payload_file = fixture.data_dir.path().join("open-long-prs.json");
    fs::write(&payload_file, Value::Array(prs).to_string()).unwrap();
    let _pr = EnvGuard::set("FAKE_GH_PR_OUT_FILE", payload_file.to_str().unwrap());
    let _issue = EnvGuard::set("FAKE_GH_ISSUE_OUT", "[]");
    let _lists = set_repo_people_lists(&labels, &assignees, &milestones);

    let view = github::view("github", &github_origin(&fixture)).unwrap();
    assert_view_within_budget(&view);
    let rows: Vec<&Value> = view["groups"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|group| group["rows"].as_array().unwrap())
        .collect();
    assert_eq!(rows.len(), 50);
    for row in rows {
        assert_row_string_caps(row);
    }
}

#[test]
fn view_truncates_long_cjk_fields_on_closed_rows() {
    let _lock = env_lock();
    let fixture = fixture();
    let title = "界".repeat(4000);
    let branch = "界".repeat(150);
    let labels: Vec<String> = (0..50)
        .map(|index| format!("label{index:02}{}", "界".repeat(60)))
        .collect();
    let assignees = plain_assignees(50);
    let milestones = cjk_milestone_titles(30);
    let row_labels: Vec<String> = (0..3)
        .map(|index| format!("row{index}{}", "界".repeat(300)))
        .collect();
    let row_label_refs: Vec<&str> = row_labels.iter().map(String::as_str).collect();
    let row_milestone = "界".repeat(400);
    let prs: Vec<Value> = (1..=50)
        .map(|number| {
            let mut pr = test_pr_value(number, &title, &row_label_refs, &[], Some(&row_milestone));
            pr["headRefName"] = json!(branch);
            pr["baseRefName"] = json!(branch);
            pr
        })
        .collect();
    let issues: Vec<Value> = (51..=100)
        .map(|number| test_issue_value(number, &title, &row_label_refs, &[], Some(&row_milestone)))
        .collect();
    let pr_file = fixture.data_dir.path().join("closed-long-prs.json");
    let issue_file = fixture.data_dir.path().join("closed-long-issues.json");
    fs::write(&pr_file, Value::Array(prs).to_string()).unwrap();
    fs::write(&issue_file, Value::Array(issues).to_string()).unwrap();
    let _closed_pr = EnvGuard::set("FAKE_GH_CLOSED_PR_OUT_FILE", pr_file.to_str().unwrap());
    let _closed_issue = EnvGuard::set(
        "FAKE_GH_CLOSED_ISSUE_OUT_FILE",
        issue_file.to_str().unwrap(),
    );
    let _lists = set_repo_people_lists(&labels, &assignees, &milestones);
    switch_mode(&fixture, "closed");

    let view = github::view("github", &github_origin(&fixture)).unwrap();
    assert_view_within_budget(&view);
    let rows: Vec<&Value> = view["groups"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|group| group["rows"].as_array().unwrap())
        .collect();
    assert_eq!(rows.len(), 100);
    for row in rows {
        assert_row_string_caps(row);
    }
}

#[test]
fn sanitized_github_bounded_closed_rows_fit_without_choices() {
    let _lock = env_lock();
    let fixture = fixture();
    let title = "界".repeat(256);
    let branch = "界".repeat(150);
    let labels: Vec<String> = (0..50)
        .map(|index| format!("label-{index:02}{}", "界".repeat(90)))
        .collect();
    let assignees = plain_assignees(50);
    let milestones: Vec<String> = (0..30)
        .map(|index| format!("m{index:02}{}", "界".repeat(250)))
        .collect();
    let current_labels: Vec<&str> = labels.iter().take(3).map(String::as_str).collect();
    let current_assignees: Vec<&str> = assignees.iter().take(2).map(String::as_str).collect();
    let current_milestone = milestones[0].as_str();
    let prs: Vec<Value> = (1..=50)
        .map(|number| {
            let mut pr = test_pr_value(
                number,
                &title,
                &current_labels,
                &current_assignees,
                Some(current_milestone),
            );
            pr["headRefName"] = json!(branch);
            pr["baseRefName"] = json!(branch);
            pr
        })
        .collect();
    let issues: Vec<Value> = (51..=100)
        .map(|number| {
            test_issue_value(
                number,
                &title,
                &current_labels,
                &current_assignees,
                Some(current_milestone),
            )
        })
        .collect();
    let pr_file = fixture.data_dir.path().join("closed-bounded-prs.json");
    let issue_file = fixture.data_dir.path().join("closed-bounded-issues.json");
    fs::write(&pr_file, Value::Array(prs).to_string()).unwrap();
    fs::write(&issue_file, Value::Array(issues).to_string()).unwrap();
    let _closed_pr = EnvGuard::set("FAKE_GH_CLOSED_PR_OUT_FILE", pr_file.to_str().unwrap());
    let _closed_issue = EnvGuard::set(
        "FAKE_GH_CLOSED_ISSUE_OUT_FILE",
        issue_file.to_str().unwrap(),
    );
    let _lists = set_repo_people_lists(&labels, &assignees, &milestones);
    switch_mode(&fixture, "closed");

    let view = github::view("github", &github_origin(&fixture)).unwrap();
    assert_view_within_budget(&view);
    let rows: Vec<&Value> = view["groups"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|group| group["rows"].as_array().unwrap())
        .collect();
    assert_eq!(rows.len(), 100);
    for row in &rows {
        assert_row_string_caps(row);
    }
    let mut raw = view.clone();
    for group in raw["groups"].as_array_mut().unwrap() {
        for row in group["rows"].as_array_mut().unwrap() {
            for action in row["actions"].as_array_mut().unwrap() {
                if let Some(object) = action.as_object_mut() {
                    object.remove("choices");
                }
            }
        }
    }
    let raw_len = serde_json::to_string(&raw).unwrap().len();
    assert!(
        raw_len <= 850_000,
        "zero-choice rows exceeded budget: {raw_len}"
    );
}

#[test]
fn milestone_clear_stale_invalid_title_warns_changed_without_edit() {
    let _lock = env_lock();
    let fixture = fixture();
    let _pr = EnvGuard::set(
        "FAKE_GH_PR_OUT",
        single_pr_with_people(2, &[], &[], Some("-dash")),
    );
    let _issue = EnvGuard::set("FAKE_GH_ISSUE_OUT", "[]");
    let _milestones = EnvGuard::set(
        "FAKE_GH_MILESTONES_OUT",
        r#"[{"title":"v1","state":"open"}]"#,
    );
    let view = github::view("github", &github_origin(&fixture)).unwrap();
    let picker = milestone_action(row_by_id(&view, "pr-2"));
    let clear_id = choice_by_label(picker, "-dash")["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(clear_id, "c:b693fbbf1c05e454");
    let _fresh = EnvGuard::set("FAKE_GH_VIEW_OUT", r#"{"milestone":{"title":"v1"}}"#);
    fs::write(&fixture.log, "").unwrap();
    let mut params = action_params(&fixture, "milestone", Some("pr-2"));
    params["args"]["choice_id"] = json!(clear_id);
    let result = github::execute("milestone", &params).unwrap();
    assert_eq!(effect_types(&result), ["notice"]);
    assert_eq!(result["effects"][0]["tone"], "warn", "{result}");
    assert_eq!(
        result["effects"][0]["text"],
        "The milestone on PR #2 changed; refresh and try again"
    );
    let log = fs::read_to_string(&fixture.log).unwrap();
    assert!(!log.contains("pr edit"), "{log}");

    let mut params = action_params(&fixture, "milestone", Some("pr-2"));
    params["args"]["choice_id"] = json!("c:not-a-digest");
    let malformed = github::execute("milestone", &params).unwrap();
    assert_eq!(malformed["effects"][0]["tone"], "error", "{malformed}");
    assert_eq!(
        malformed["effects"][0]["text"],
        "Unknown milestone; reopen the picker"
    );
}

#[test]
fn current_cjk_milestone_stays_clearable_in_full_view() {
    let _lock = env_lock();
    let fixture = fixture();
    let current_milestone = "𠀀".repeat(256);
    let row_title = "終".repeat(80);
    let _closed_pr = payload_file_env(
        &fixture,
        "FAKE_GH_CLOSED_PR_OUT_FILE",
        "current-cjk-prs.json",
        Value::Array(
            (1..=50)
                .map(|number| test_pr_value(number, &row_title, &[], &[], Some(&current_milestone)))
                .collect(),
        )
        .to_string(),
    );
    let _closed_issue = payload_file_env(
        &fixture,
        "FAKE_GH_CLOSED_ISSUE_OUT_FILE",
        "current-cjk-issues.json",
        Value::Array(
            (51..=100)
                .map(|number| {
                    test_issue_value(number, &row_title, &[], &[], Some(&current_milestone))
                })
                .collect(),
        )
        .to_string(),
    );
    let _milestones = EnvGuard::set(
        "FAKE_GH_MILESTONES_OUT",
        r#"[{"title":"next","state":"open"}]"#,
    );
    switch_mode(&fixture, "closed");

    let view = github::view("github", &github_origin(&fixture)).unwrap();
    let row = row_by_id(&view, "pr-1");
    let picker = milestone_action(row);
    let choices = picker["choices"].as_array().unwrap();
    let clear_choice = choices
        .iter()
        .find(|choice| choice["subtitle"] == "current")
        .unwrap_or_else(|| panic!("missing current milestone choice in {picker}"));
    let expected_label: String = current_milestone.chars().take(200).collect();
    assert_eq!(clear_choice["label"], expected_label);
    let clear_id = clear_choice["id"].as_str().unwrap().to_string();
    assert!(clear_id.starts_with("c:"), "{clear_id}");
    let digest = &clear_id[2..];
    assert_eq!(digest.len(), 16, "{clear_id}");
    assert!(
        digest.bytes().all(|byte| byte.is_ascii_hexdigit()),
        "{clear_id}"
    );

    let argv_out = fixture.data_dir.path().join("argv.out");
    let _argv = EnvGuard::set("FAKE_GH_ARGV_OUT", argv_out.to_string_lossy().to_string());
    let _fresh = EnvGuard::set(
        "FAKE_GH_VIEW_OUT",
        json!({ "milestone": { "title": current_milestone } }).to_string(),
    );
    fs::write(&argv_out, "").unwrap();
    let mut params = action_params(&fixture, "milestone", Some("pr-1"));
    params["args"]["choice_id"] = json!(clear_id);
    let cleared = github::execute("milestone", &params).unwrap();
    assert_eq!(effect_types(&cleared), ["notice", "refresh"]);
    assert_eq!(cleared["effects"][0]["tone"], "ok");
    let expected_notice: String = format!("Cleared milestone `{current_milestone}` from PR #1")
        .chars()
        .take(180)
        .collect();
    assert_eq!(cleared["effects"][0]["text"], expected_notice);
    assert_eq!(
        read_argv(&argv_out),
        [
            "pr",
            "edit",
            "1",
            "--remove-milestone",
            "--repo=github.com/owner/repo"
        ]
    );
}

#[test]
fn ordinary_pickers_are_not_over_trimmed_open_prs() {
    let _lock = env_lock();
    let fixture = fixture();
    let labels: Vec<String> = (0..30).map(|index| format!("label-{index:02}")).collect();
    let assignees = plain_assignees(10);
    let milestones: Vec<String> = (0..8)
        .map(|index| format!("milestone-{index:02}"))
        .collect();
    let _pr = EnvGuard::set(
        "FAKE_GH_PR_OUT",
        Value::Array(
            (1..=50)
                .map(|number| test_pr_value(number, "Open PR", &[], &[], None))
                .collect(),
        )
        .to_string(),
    );
    // The open-PR view also fetches issues; they must not halve the budget.
    let _issue = EnvGuard::set(
        "FAKE_GH_ISSUE_OUT",
        Value::Array(
            (51..=100)
                .map(|number| test_issue_value(number, "Open issue", &[], &[], None))
                .collect(),
        )
        .to_string(),
    );
    let _lists = set_repo_people_lists(&labels, &assignees, &milestones);

    let view = github::view("github", &github_origin(&fixture)).unwrap();
    assert_view_within_budget(&view);
    let rows: Vec<&Value> = view["groups"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|group| group["rows"].as_array().unwrap())
        .collect();
    assert_eq!(rows.len(), 50);
    for row in rows {
        assert_eq!(labels_action(row)["choices"].as_array().unwrap().len(), 30);
        assert_eq!(
            assignees_action(row)["choices"].as_array().unwrap().len(),
            10
        );
        assert_eq!(
            milestone_action(row)["choices"].as_array().unwrap().len(),
            8
        );
    }
}

#[test]
fn ordinary_pickers_are_not_over_trimmed_closed_rows() {
    let _lock = env_lock();
    let fixture = fixture();
    let labels: Vec<String> = (0..30).map(|index| format!("label-{index:02}")).collect();
    let assignees = plain_assignees(10);
    let milestones: Vec<String> = (0..8)
        .map(|index| format!("milestone-{index:02}"))
        .collect();
    let _closed_pr = EnvGuard::set(
        "FAKE_GH_CLOSED_PR_OUT",
        Value::Array(
            (1..=50)
                .map(|number| test_pr_value(number, "Closed PR", &[], &[], None))
                .collect(),
        )
        .to_string(),
    );
    let _closed_issue = EnvGuard::set(
        "FAKE_GH_CLOSED_ISSUE_OUT",
        Value::Array(
            (51..=100)
                .map(|number| test_issue_value(number, "Closed issue", &[], &[], None))
                .collect(),
        )
        .to_string(),
    );
    let _lists = set_repo_people_lists(&labels, &assignees, &milestones);
    switch_mode(&fixture, "closed");

    let view = github::view("github", &github_origin(&fixture)).unwrap();
    assert_view_within_budget(&view);
    let rows: Vec<&Value> = view["groups"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|group| group["rows"].as_array().unwrap())
        .collect();
    assert_eq!(rows.len(), 100);
    for row in rows {
        assert_eq!(labels_action(row)["choices"].as_array().unwrap().len(), 30);
        assert_eq!(
            assignees_action(row)["choices"].as_array().unwrap().len(),
            10
        );
        assert_eq!(
            milestone_action(row)["choices"].as_array().unwrap().len(),
            8
        );
    }
}

#[test]
fn ordinary_pickers_are_not_over_trimmed_fifty_labels() {
    let _lock = env_lock();
    let fixture = fixture();
    let labels: Vec<String> = (0..50).map(|index| format!("label-{index:02}")).collect();
    let _pr = EnvGuard::set(
        "FAKE_GH_PR_OUT",
        Value::Array(
            (1..=50)
                .map(|number| test_pr_value(number, "Open PR", &[], &[], None))
                .collect(),
        )
        .to_string(),
    );
    let _issue = EnvGuard::set(
        "FAKE_GH_ISSUE_OUT",
        Value::Array(
            (51..=100)
                .map(|number| test_issue_value(number, "Open issue", &[], &[], None))
                .collect(),
        )
        .to_string(),
    );
    let _lists = set_repo_people_lists(&labels, &[], &[]);

    let view = github::view("github", &github_origin(&fixture)).unwrap();
    assert_view_within_budget(&view);
    let rows: Vec<&Value> = view["groups"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|group| group["rows"].as_array().unwrap())
        .collect();
    assert_eq!(rows.len(), 50);
    for row in rows {
        assert_eq!(labels_action(row)["choices"].as_array().unwrap().len(), 50);
    }
}

#[test]
fn milestone_picker_offers_current_milestone_without_validating_title() {
    let _lock = env_lock();
    let fixture = fixture();
    let _pr = EnvGuard::set(
        "FAKE_GH_PR_OUT",
        single_pr_with_people(2, &[], &[], Some("-dash")),
    );
    let _issue = EnvGuard::set("FAKE_GH_ISSUE_OUT", "[]");
    let _milestones = EnvGuard::set(
        "FAKE_GH_MILESTONES_OUT",
        r#"[{"title":"v1.0","state":"open"}]"#,
    );

    let view = github::view("github", &github_origin(&fixture)).unwrap();
    let picker = milestone_action(row_by_id(&view, "pr-2"));
    let choices = picker["choices"].as_array().unwrap();
    assert_eq!(choices[0]["label"], "-dash");
    assert_eq!(choices[0]["subtitle"], "current");
    assert_eq!(choices[0]["id"], "c:b693fbbf1c05e454");
    assert_eq!(choices[1]["label"], "v1.0");
}

#[test]
fn badges_cap_worst_case_item_and_degrade_labels() {
    let _lock = env_lock();
    let fixture = fixture();
    let prs = json!([{
        "number": 5,
        "title": "Worst case badges",
        "author": { "login": "alice" },
        "headRefName": "feat/badges",
        "baseRefName": "main",
        "isDraft": true,
        "reviewDecision": "APPROVED",
        "statusCheckRollup": [
            { "conclusion": "SUCCESS", "status": "COMPLETED" }
        ],
        "labels": [
            { "name": "label-a" },
            { "name": "label-b" },
            { "name": "label-c" },
            { "name": "label-d" }
        ],
        "assignees": [
            { "login": "alice" },
            { "login": "bob" },
            { "login": "carol" },
            { "login": "dave" }
        ],
        "milestone": { "title": "v1.0" },
        "updatedAt": ago_rfc3339(1, 0),
        "url": "https://github.com/owner/repo/pull/5",
        "headRefOid": "abc123",
        "mergeable": "CONFLICTING"
    }])
    .to_string();
    let _pr = EnvGuard::set("FAKE_GH_PR_OUT", prs);
    let _issue = EnvGuard::set("FAKE_GH_ISSUE_OUT", "[]");
    let view = github::view("github", &github_origin(&fixture)).unwrap();
    let row = row_by_id(&view, "pr-5");
    let badges = badge_texts(row);
    assert!(badges.len() <= 12, "{badges:?}");
    assert_eq!(
        badges,
        [
            "Draft",
            "Approved",
            "Checks passed",
            "Conflicts",
            "milestone: v1.0",
            "@alice",
            "@bob",
            "@carol",
            "+1",
            "label-a",
            "label-b",
            "+2"
        ]
    );
}

#[test]
fn assignee_and_milestone_caches_ttl_refetch_and_failure_keeps_view() {
    let _lock = env_lock();
    let fixture = fixture();
    let _pr = EnvGuard::set("FAKE_GH_PR_OUT", pr_payload());
    let _issue = EnvGuard::set("FAKE_GH_ISSUE_OUT", issue_payload());
    let _assignees = EnvGuard::set(
        "FAKE_GH_ASSIGNEES_OUT",
        r#"[{"login":"alice"},{"login":"-bad"},{"login":"bob"},{"login":"alice"}]"#,
    );
    let _milestones = EnvGuard::set(
        "FAKE_GH_MILESTONES_OUT",
        r#"[{"title":"v1.0","state":"open"},{"title":"old","state":"closed"},{"title":"-bad","state":"open"}]"#,
    );
    github::view("github", &github_origin(&fixture)).unwrap();
    let log = fs::read_to_string(&fixture.log).unwrap();
    let api_calls = |log: &str, kind: &str| {
        log.lines()
            .filter(|line| line.starts_with("api ") && line.contains(kind))
            .count()
    };
    assert_eq!(api_calls(&log, "assignees"), 1, "{log}");
    assert_eq!(api_calls(&log, "milestones"), 1, "{log}");
    assert!(
        log.lines().any(|line| {
            line == "api --hostname=github.com repos/owner/repo/assignees?per_page=100"
        }),
        "{log}"
    );
    assert!(
        log.lines().any(|line| {
            line == "api --hostname=github.com repos/owner/repo/milestones?state=all&per_page=100"
        }),
        "{log}"
    );
    let cache_dir = fixture.data_dir.path().join("cache");
    let assignees_file = cache_dir.join(format!("{}-assignees.json", repo_key("repo")));
    let milestones_file = cache_dir.join(format!("{}-milestones.json", repo_key("repo")));
    assert!(assignees_file.exists());
    assert!(milestones_file.exists());
    let cached_assignees: Value =
        serde_json::from_str(&fs::read_to_string(&assignees_file).unwrap()).unwrap();
    assert_eq!(cached_assignees["assignees"], json!(["alice", "bob"]));
    let cached_milestones: Value =
        serde_json::from_str(&fs::read_to_string(&milestones_file).unwrap()).unwrap();
    assert_eq!(
        cached_milestones["milestones"],
        json!([
            { "title": "v1.0", "state": "open" },
            { "title": "old", "state": "closed" }
        ])
    );

    // A fresh cache is reused without another api call.
    fs::write(&fixture.log, "").unwrap();
    github::view("github", &github_origin(&fixture)).unwrap();
    let log = fs::read_to_string(&fixture.log).unwrap();
    assert_eq!(api_calls(&log, "assignees"), 0, "{log}");
    assert_eq!(api_calls(&log, "milestones"), 0, "{log}");

    // An expired cache is refetched.
    for file in [&assignees_file, &milestones_file] {
        let mut cache: Value = serde_json::from_str(&fs::read_to_string(file).unwrap()).unwrap();
        cache["fetched_at"] = json!(0);
        fs::write(file, cache.to_string()).unwrap();
    }
    fs::write(&fixture.log, "").unwrap();
    github::view("github", &github_origin(&fixture)).unwrap();
    let log = fs::read_to_string(&fixture.log).unwrap();
    assert_eq!(api_calls(&log, "assignees"), 1, "{log}");
    assert_eq!(api_calls(&log, "milestones"), 1, "{log}");

    // Api failure leaves the rows usable and drops no bad data into the cache.
    fs::remove_file(&assignees_file).unwrap();
    fs::remove_file(&milestones_file).unwrap();
    let _a_exit = EnvGuard::set("FAKE_GH_ASSIGNEES_EXIT", "1");
    let _a_err = EnvGuard::set("FAKE_GH_ASSIGNEES_ERR", "denied ghp_ASSIGNEESECRET");
    let _m_exit = EnvGuard::set("FAKE_GH_MILESTONES_EXIT", "1");
    let _m_err = EnvGuard::set("FAKE_GH_MILESTONES_ERR", "denied ghp_MILESTONESECRET");
    fs::write(&fixture.log, "").unwrap();
    let view = github::view("github", &github_origin(&fixture)).unwrap();
    assert_eq!(row_by_id(&view, "pr-1")["title"], "#1 Approved change");
    assert!(view["error_text"].is_null(), "{view}");
    assert!(!view.to_string().contains("ghp_ASSIGNEESECRET"));
    assert!(!view.to_string().contains("ghp_MILESTONESECRET"));
    assert!(!assignees_file.exists());
    assert!(!milestones_file.exists());
}

#[test]
fn assignees_picker_orders_current_first_filters_invalid_and_caps_at_fifty() {
    let _lock = env_lock();
    let fixture = fixture();
    let _pr = EnvGuard::set(
        "FAKE_GH_PR_OUT",
        single_pr_with_people(2, &[], &["carol", "bob"], None),
    );
    let _issue = EnvGuard::set("FAKE_GH_ISSUE_OUT", "[]");
    let long_login = "a".repeat(40);
    let assignees_json = json!([
        {"login":"carol"},
        {"login":"bob"},
        {"login":"dependabot[bot]"},
        {"login":"alice"},
        {"login":"-dash"},
        {"login":"--flag"},
        {"login":"trailing-"},
        {"login":"two--hyphens"},
        {"login": long_login},
        {"login":"ünicode"},
        {"login":"bad[bot]x"},
        {"login":"[bot]"},
        {"login":"carol"}
    ])
    .to_string();
    let _assignees = EnvGuard::set("FAKE_GH_ASSIGNEES_OUT", assignees_json);
    let view = github::view("github", &github_origin(&fixture)).unwrap();
    let picker = assignees_action(row_by_id(&view, "pr-2"));
    assert_eq!(picker["label"], "Assignees on PR #2");
    assert_eq!(picker["key"], "A");
    let choices = picker["choices"].as_array().unwrap();
    let offered: Vec<&str> = choices
        .iter()
        .map(|choice| choice["label"].as_str().unwrap())
        .collect();
    assert_eq!(offered, ["bob", "carol", "alice", "dependabot[bot]"]);
    for (index, choice) in choices.iter().enumerate() {
        let current = index < 2;
        assert_eq!(choice["subtitle"] == "current", current, "{choice}");
        let id = choice["id"].as_str().unwrap();
        assert!(is_valid_view_id(id), "{id}");
        assert!(id.starts_with(if current { "r:" } else { "a:" }), "{id}");
        assert_eq!(choice["confirm"]["danger"], false);
    }
    assert_eq!(
        choice_by_label(picker, "bob")["confirm"]["title"],
        "Unassign bob from PR #2?"
    );
    assert_eq!(
        choice_by_label(picker, "alice")["confirm"]["title"],
        "Assign alice to PR #2?"
    );
    assert!(choice_by_label(picker, "alice")["subtitle"].is_null());
}

#[test]
fn assignees_picker_caps_at_fifty_keeping_current() {
    let _lock = env_lock();
    let fixture = fixture();
    let names: Vec<String> = (0..60).map(|index| format!("l{index:02}")).collect();
    let assignees_json = json!(
        names
            .iter()
            .map(|login| json!({ "login": login }))
            .collect::<Vec<_>>()
    )
    .to_string();
    let _assignees = EnvGuard::set("FAKE_GH_ASSIGNEES_OUT", assignees_json);
    let _pr = EnvGuard::set("FAKE_GH_PR_OUT", "[]");
    let _issue = EnvGuard::set(
        "FAKE_GH_ISSUE_OUT",
        single_issue_with_people(10, &[], &["l55"], None),
    );
    let mut mode = action_params(&fixture, "mode", None);
    mode["args"]["choice_id"] = json!("issues");
    github::execute("mode", &mode).unwrap();
    let view = github::view("github", &github_origin(&fixture)).unwrap();
    let picker = assignees_action(row_by_id(&view, "issue-10"));
    assert_eq!(picker["label"], "Assignees on issue #10");
    let choices = picker["choices"].as_array().unwrap();
    assert_eq!(choices.len(), 50);
    assert_eq!(choices[0]["label"], "l55");
    assert_eq!(choices[0]["subtitle"], "current");
    assert_eq!(choices[1]["label"], "l00");
    assert_eq!(choices[49]["label"], "l48");
    assert!(
        choices
            .iter()
            .all(|choice| is_valid_view_id(choice["id"].as_str().unwrap()))
    );
}

#[test]
fn assignees_action_adds_and_removes_on_prs_and_issues() {
    let _lock = env_lock();
    let fixture = fixture();
    let _assignees = EnvGuard::set(
        "FAKE_GH_ASSIGNEES_OUT",
        r#"[{"login":"alice"},{"login":"bob"},{"login":"dependabot[bot]"}]"#,
    );
    let _pr = EnvGuard::set("FAKE_GH_PR_OUT", single_pr_with_people(2, &[], &[], None));
    let _issue = EnvGuard::set("FAKE_GH_ISSUE_OUT", "[]");
    let argv_out = fixture.data_dir.path().join("argv.out");
    let _argv = EnvGuard::set("FAKE_GH_ARGV_OUT", argv_out.to_string_lossy().to_string());

    let view = github::view("github", &github_origin(&fixture)).unwrap();
    let log = fs::read_to_string(&fixture.log).unwrap();
    assert!(
        log.lines().any(|line| {
            line == "api --hostname=github.com repos/owner/repo/assignees?per_page=100"
        }),
        "{log}"
    );
    let picker = assignees_action(row_by_id(&view, "pr-2"));
    let add_choice = choice_by_label(picker, "alice");
    let add_id = add_choice["id"].as_str().unwrap().to_string();

    // Add an assignee to an open PR; the digest hex is case-insensitive.
    let fresh = EnvGuard::set("FAKE_GH_VIEW_OUT", r#"{"assignees":[]}"#);
    let uppercase_id = format!("{}{}", &add_id[..2], add_id[2..].to_ascii_uppercase());
    let mut params = action_params(&fixture, "assignees", Some("pr-2"));
    params["args"]["choice_id"] = json!(uppercase_id);
    fs::write(&argv_out, "").unwrap();
    fs::write(&fixture.log, "").unwrap();
    let result = github::execute("assignees", &params).unwrap();
    assert_eq!(effect_types(&result), ["notice", "refresh"], "{result}");
    assert_eq!(result["effects"][0]["tone"], "ok", "{result}");
    assert_eq!(
        result["effects"][0]["text"], "Assigned alice to PR #2",
        "{result}"
    );
    assert_eq!(
        read_argv(&argv_out),
        [
            "pr",
            "edit",
            "2",
            "--add-assignee",
            "alice",
            "--repo=github.com/owner/repo"
        ]
    );
    let log = fs::read_to_string(&fixture.log).unwrap();
    assert!(
        log.lines()
            .any(|line| { line == "pr view 2 --json assignees --repo=github.com/owner/repo" }),
        "{log}"
    );
    assert!(
        !log.contains("assignees?per_page"),
        "fresh cache reused: {log}"
    );
    assert_eq!(
        cache_file_names(&fixture),
        surviving_list_caches(),
        "assignee action drops rows and labels but keeps candidate lists"
    );
    drop(fresh);

    // Unassign works when fresh login casing differs from the cached login.
    let _pr_with_assignee = EnvGuard::set(
        "FAKE_GH_PR_OUT",
        single_pr_with_people(2, &[], &["alice"], None),
    );
    let view = github::view("github", &github_origin(&fixture)).unwrap();
    let picker = assignees_action(row_by_id(&view, "pr-2"));
    let remove_choice = choice_by_label(picker, "alice");
    assert_eq!(remove_choice["subtitle"], "current");
    assert_eq!(
        remove_choice["confirm"]["title"],
        "Unassign alice from PR #2?"
    );
    let fresh = EnvGuard::set("FAKE_GH_VIEW_OUT", r#"{"assignees":[{"login":"Alice"}]}"#);
    let mut params = action_params(&fixture, "assignees", Some("pr-2"));
    params["args"]["choice_id"] = remove_choice["id"].clone();
    fs::write(&argv_out, "").unwrap();
    let result = github::execute("assignees", &params).unwrap();
    assert_eq!(effect_types(&result), ["notice", "refresh"]);
    assert_eq!(result["effects"][0]["text"], "Unassigned alice from PR #2");
    assert_eq!(
        read_argv(&argv_out),
        [
            "pr",
            "edit",
            "2",
            "--remove-assignee",
            "alice",
            "--repo=github.com/owner/repo"
        ]
    );
    drop(fresh);

    // Issue rows use `gh issue edit` and accept a `[bot]` login.
    let mut mode = action_params(&fixture, "mode", None);
    mode["args"]["choice_id"] = json!("issues");
    github::execute("mode", &mode).unwrap();
    let _issue_empty = EnvGuard::set(
        "FAKE_GH_ISSUE_OUT",
        single_issue_with_people(10, &[], &[], None),
    );
    let view = github::view("github", &github_origin(&fixture)).unwrap();
    let picker = assignees_action(row_by_id(&view, "issue-10"));
    assert_eq!(picker["label"], "Assignees on issue #10");
    let add_bot = choice_by_label(picker, "dependabot[bot]");
    assert_eq!(
        add_bot["confirm"]["title"],
        "Assign dependabot[bot] to issue #10?"
    );
    let fresh = EnvGuard::set("FAKE_GH_VIEW_OUT", r#"{"assignees":[]}"#);
    let mut params = action_params(&fixture, "assignees", Some("issue-10"));
    params["args"]["choice_id"] = add_bot["id"].clone();
    fs::write(&argv_out, "").unwrap();
    let result = github::execute("assignees", &params).unwrap();
    assert_eq!(effect_types(&result), ["notice", "refresh"]);
    assert_eq!(
        result["effects"][0]["text"],
        "Assigned dependabot[bot] to issue #10"
    );
    assert_eq!(
        read_argv(&argv_out),
        [
            "issue",
            "edit",
            "10",
            "--add-assignee",
            "dependabot[bot]",
            "--repo=github.com/owner/repo"
        ]
    );
    drop(fresh);

    let _issue_assigned = EnvGuard::set(
        "FAKE_GH_ISSUE_OUT",
        single_issue_with_people(10, &[], &["dependabot[bot]"], None),
    );
    let view = github::view("github", &github_origin(&fixture)).unwrap();
    let picker = assignees_action(row_by_id(&view, "issue-10"));
    let remove_bot = choice_by_label(picker, "dependabot[bot]");
    assert_eq!(remove_bot["subtitle"], "current");
    let fresh = EnvGuard::set(
        "FAKE_GH_VIEW_OUT",
        r#"{"assignees":[{"login":"dependabot[bot]"}]}"#,
    );
    let mut params = action_params(&fixture, "assignees", Some("issue-10"));
    params["args"]["choice_id"] = remove_bot["id"].clone();
    fs::write(&argv_out, "").unwrap();
    let result = github::execute("assignees", &params).unwrap();
    assert_eq!(effect_types(&result), ["notice", "refresh"]);
    assert_eq!(
        result["effects"][0]["text"],
        "Unassigned dependabot[bot] from issue #10"
    );
    assert_eq!(
        read_argv(&argv_out),
        [
            "issue",
            "edit",
            "10",
            "--remove-assignee",
            "dependabot[bot]",
            "--repo=github.com/owner/repo"
        ]
    );
    drop(fresh);
}

#[test]
fn assignees_action_refuses_mismatch_free_text_uncached_and_unauthenticated() {
    let _lock = env_lock();
    let fixture = fixture();
    let _assignees = EnvGuard::set(
        "FAKE_GH_ASSIGNEES_OUT",
        r#"[{"login":"alice"},{"login":"bob"}]"#,
    );
    let _pr = EnvGuard::set(
        "FAKE_GH_PR_OUT",
        single_pr_with_people(2, &[], &["bob"], None),
    );
    let _issue = EnvGuard::set("FAKE_GH_ISSUE_OUT", "[]");
    let view = github::view("github", &github_origin(&fixture)).unwrap();
    let picker = assignees_action(row_by_id(&view, "pr-2"));
    let remove_bob = choice_by_label(picker, "bob")["id"]
        .as_str()
        .unwrap()
        .to_string();
    let add_alice = choice_by_label(picker, "alice")["id"]
        .as_str()
        .unwrap()
        .to_string();
    fs::write(&fixture.log, "").unwrap();

    // Missing choice id.
    let params = action_params(&fixture, "assignees", Some("pr-2"));
    let missing = github::execute("assignees", &params).unwrap();
    assert_eq!(effect_types(&missing), ["notice"]);
    assert_eq!(missing["effects"][0]["tone"], "warn");
    assert_eq!(
        missing["effects"][0]["text"],
        "Choose an assignee from the picker"
    );

    // Free text and malformed ids never resolve to a login.
    for free in ["alice", "free text", "a:", "x:0000", ""] {
        let mut params = action_params(&fixture, "assignees", Some("pr-2"));
        params["args"]["choice_id"] = json!(free);
        let refused = github::execute("assignees", &params).unwrap();
        assert_eq!(refused["effects"][0]["tone"], "error", "{free:?}");
        assert_eq!(
            refused["effects"][0]["text"], "Unknown assignee; reopen the picker",
            "{free:?}"
        );
    }
    let fresh = EnvGuard::set("FAKE_GH_VIEW_OUT", r#"{"assignees":[]}"#);
    let mut params = action_params(&fixture, "assignees", Some("pr-2"));
    params["args"]["choice_id"] = json!(format!("a:{}", "0".repeat(16)));
    let unknown = github::execute("assignees", &params).unwrap();
    assert_eq!(unknown["effects"][0]["tone"], "error", "{unknown}");
    assert_eq!(
        unknown["effects"][0]["text"], "That user is not in this repository's assignee list",
        "{unknown}"
    );
    drop(fresh);

    // Add when the fresh state already has the user assigned.
    let fresh = EnvGuard::set("FAKE_GH_VIEW_OUT", r#"{"assignees":[{"login":"alice"}]}"#);
    let mut params = action_params(&fixture, "assignees", Some("pr-2"));
    params["args"]["choice_id"] = json!(add_alice);
    let mismatch = github::execute("assignees", &params).unwrap();
    assert_eq!(effect_types(&mismatch), ["notice"]);
    assert_eq!(mismatch["effects"][0]["tone"], "warn");
    assert_eq!(
        mismatch["effects"][0]["text"],
        "The assignees on PR #2 changed; refresh and try again"
    );
    drop(fresh);

    // Remove when the fresh state no longer has the user assigned.
    let fresh = EnvGuard::set("FAKE_GH_VIEW_OUT", r#"{"assignees":[]}"#);
    let mut params = action_params(&fixture, "assignees", Some("pr-2"));
    params["args"]["choice_id"] = json!(remove_bob);
    let mismatch = github::execute("assignees", &params).unwrap();
    assert_eq!(effect_types(&mismatch), ["notice"]);
    assert_eq!(mismatch["effects"][0]["tone"], "warn");
    assert_eq!(
        mismatch["effects"][0]["text"],
        "The assignees on PR #2 changed; refresh and try again"
    );
    drop(fresh);

    // Rows missing from every cache refuse before any gh call.
    let mut params = action_params(&fixture, "assignees", Some("pr-999"));
    params["args"]["choice_id"] = json!(add_alice);
    let missing_row = github::execute("assignees", &params).unwrap();
    assert_eq!(effect_types(&missing_row), ["notice"]);
    assert_eq!(missing_row["effects"][0]["tone"], "warn");
    assert_eq!(
        missing_row["effects"][0]["text"],
        "PR #999 is not in this repository's view; refresh and try again"
    );
    let mut params = action_params(&fixture, "assignees", Some("discussion-5"));
    params["args"]["choice_id"] = json!(add_alice);
    let unknown_row = github::execute("assignees", &params).unwrap();
    assert_eq!(unknown_row["effects"][0]["tone"], "error");
    assert_eq!(unknown_row["effects"][0]["text"], "Unknown row");

    // Host authentication is required.
    let _auth = EnvGuard::set("FAKE_GH_AUTH_EXIT", "1");
    let mut params = action_params(&fixture, "assignees", Some("pr-2"));
    params["args"]["choice_id"] = json!(add_alice);
    let unauth = github::execute("assignees", &params).unwrap();
    assert_eq!(effect_types(&unauth), ["notice"]);
    assert_eq!(unauth["effects"][0]["tone"], "error");
    assert_eq!(unauth["effects"][0]["text"], "Run `gh auth login`");
    drop(_auth);

    let log = fs::read_to_string(&fixture.log).unwrap();
    assert!(!log.contains("pr edit"), "{log}");
    assert!(!log.contains("issue edit"), "{log}");
}

#[test]
fn assignees_action_accepts_closed_rows_and_removes_user_missing_from_repo_list() {
    let _lock = env_lock();
    let fixture = fixture();
    let _assignees = EnvGuard::set("FAKE_GH_ASSIGNEES_OUT", r#"[{"login":"alice"}]"#);
    let _pr = EnvGuard::set("FAKE_GH_PR_OUT", "[]");
    let _issue = EnvGuard::set("FAKE_GH_ISSUE_OUT", "[]");
    let _closed_pr = EnvGuard::set("FAKE_GH_CLOSED_PR_OUT", closed_pr_payload());
    let _closed_issue = EnvGuard::set("FAKE_GH_CLOSED_ISSUE_OUT", closed_issue_payload());
    let argv_out = fixture.data_dir.path().join("argv.out");
    let _argv = EnvGuard::set("FAKE_GH_ARGV_OUT", argv_out.to_string_lossy().to_string());
    let mut mode = action_params(&fixture, "mode", None);
    mode["args"]["choice_id"] = json!("closed");
    github::execute("mode", &mode).unwrap();

    let view = github::view("github", &github_origin(&fixture)).unwrap();
    let picker = assignees_action(row_by_id(&view, "pr-7"));
    let add = choice_by_label(picker, "alice")["id"]
        .as_str()
        .unwrap()
        .to_string();
    let fresh = EnvGuard::set("FAKE_GH_VIEW_OUT", r#"{"assignees":[]}"#);
    let mut params = action_params(&fixture, "assignees", Some("pr-7"));
    params["args"]["choice_id"] = json!(add);
    fs::write(&argv_out, "").unwrap();
    let result = github::execute("assignees", &params).unwrap();
    assert_eq!(effect_types(&result), ["notice", "refresh"]);
    assert_eq!(result["effects"][0]["text"], "Assigned alice to PR #7");
    assert_eq!(
        read_argv(&argv_out),
        [
            "pr",
            "edit",
            "7",
            "--add-assignee",
            "alice",
            "--repo=github.com/owner/repo"
        ]
    );
    drop(fresh);

    // Removing an assignee no longer in the repository candidate list still
    // resolves from the fresh item state.
    let mut mode = action_params(&fixture, "mode", None);
    mode["args"]["choice_id"] = json!("prs");
    github::execute("mode", &mode).unwrap();
    let _pr_with_ghost = EnvGuard::set(
        "FAKE_GH_PR_OUT",
        single_pr_with_people(2, &[], &["ghost"], None),
    );
    let view = github::view("github", &github_origin(&fixture)).unwrap();
    let picker = assignees_action(row_by_id(&view, "pr-2"));
    let remove = choice_by_label(picker, "ghost");
    assert_eq!(remove["subtitle"], "current");
    assert_eq!(remove["confirm"]["title"], "Unassign ghost from PR #2?");
    let fresh = EnvGuard::set("FAKE_GH_VIEW_OUT", r#"{"assignees":[{"login":"ghost"}]}"#);
    let mut params = action_params(&fixture, "assignees", Some("pr-2"));
    params["args"]["choice_id"] = remove["id"].clone();
    fs::write(&argv_out, "").unwrap();
    let result = github::execute("assignees", &params).unwrap();
    assert_eq!(effect_types(&result), ["notice", "refresh"]);
    assert_eq!(result["effects"][0]["text"], "Unassigned ghost from PR #2");
    assert_eq!(
        read_argv(&argv_out),
        [
            "pr",
            "edit",
            "2",
            "--remove-assignee",
            "ghost",
            "--repo=github.com/owner/repo"
        ]
    );
    drop(fresh);
}

#[test]
fn assignees_action_refuses_when_candidate_or_fresh_fetch_fails() {
    let _lock = env_lock();
    let fixture = fixture();
    let _pr = EnvGuard::set(
        "FAKE_GH_PR_OUT",
        single_pr_with_people(2, &[], &["ghost"], None),
    );
    let _issue = EnvGuard::set("FAKE_GH_ISSUE_OUT", "[]");

    // Candidate fetch failure leaves rows usable; a current assignee is still
    // offered for removal, and adds still refuse with a redacted notice.
    let argv_out = fixture.data_dir.path().join("argv.out");
    let _argv = EnvGuard::set("FAKE_GH_ARGV_OUT", argv_out.to_string_lossy().to_string());
    let _assignees_exit = EnvGuard::set("FAKE_GH_ASSIGNEES_EXIT", "1");
    let _assignees_err = EnvGuard::set("FAKE_GH_ASSIGNEES_ERR", "denied ghp_ASSIGNSECRET");
    let view = github::view("github", &github_origin(&fixture)).unwrap();
    assert_eq!(row_by_id(&view, "pr-2")["title"], "#2 Single PR");
    assert!(view["error_text"].is_null(), "{view}");
    let picker = assignees_action(row_by_id(&view, "pr-2"));
    let choices = picker["choices"].as_array().unwrap();
    assert_eq!(choices.len(), 1);
    assert_eq!(choices[0]["label"], "ghost");
    assert_eq!(choices[0]["subtitle"], "current");
    assert!(choices[0]["id"].as_str().unwrap().starts_with("r:"));
    let remove_choice = choices[0]["id"].clone();
    fs::write(&fixture.log, "").unwrap();
    let fresh_empty = EnvGuard::set("FAKE_GH_VIEW_OUT", r#"{"assignees":[]}"#);
    let mut params = action_params(&fixture, "assignees", Some("pr-2"));
    params["args"]["choice_id"] = json!(format!("a:{}", "0".repeat(16)));
    let refused = github::execute("assignees", &params).unwrap();
    assert_eq!(effect_types(&refused), ["notice"]);
    assert_eq!(refused["effects"][0]["tone"], "error");
    let text = refused["effects"][0]["text"].as_str().unwrap();
    assert!(text.contains("Could not load assignees"), "{text}");
    assert!(
        !refused.to_string().contains("ghp_ASSIGNSECRET"),
        "{refused}"
    );
    drop(fresh_empty);

    // A well-formed removal digest missing from the fresh state still warns
    // that the assignees changed, even without the candidate list.
    let fresh_changed = EnvGuard::set("FAKE_GH_VIEW_OUT", r#"{"assignees":[]}"#);
    let mut params = action_params(&fixture, "assignees", Some("pr-2"));
    params["args"]["choice_id"] = json!(remove_choice.clone());
    fs::write(&argv_out, "").unwrap();
    let stale = github::execute("assignees", &params).unwrap();
    assert_eq!(effect_types(&stale), ["notice"]);
    assert_eq!(stale["effects"][0]["tone"], "warn", "{stale}");
    assert_eq!(
        stale["effects"][0]["text"],
        "The assignees on PR #2 changed; refresh and try again"
    );
    assert!(
        !read_argv(&argv_out).iter().any(|arg| arg == "edit"),
        "{:?}",
        read_argv(&argv_out)
    );
    drop(fresh_changed);

    // Removal resolves the login against the fresh item state, so it still
    // succeeds while the candidate fetch is failing.
    let fresh_ghost = EnvGuard::set("FAKE_GH_VIEW_OUT", r#"{"assignees":[{"login":"ghost"}]}"#);
    let mut params = action_params(&fixture, "assignees", Some("pr-2"));
    params["args"]["choice_id"] = json!(remove_choice);
    fs::write(&argv_out, "").unwrap();
    let removed = github::execute("assignees", &params).unwrap();
    assert_eq!(effect_types(&removed), ["notice", "refresh"]);
    assert_eq!(removed["effects"][0]["tone"], "ok");
    assert_eq!(removed["effects"][0]["text"], "Unassigned ghost from PR #2");
    assert_eq!(
        read_argv(&argv_out),
        [
            "pr",
            "edit",
            "2",
            "--remove-assignee",
            "ghost",
            "--repo=github.com/owner/repo"
        ]
    );
    drop(fresh_ghost);

    let log = fs::read_to_string(&fixture.log).unwrap();
    assert!(!log.contains("--add-assignee"), "{log}");
    drop(_assignees_exit);
    drop(_assignees_err);

    // A successful candidate fetch caches the list; fresh verification then
    // fails with a redacted error.
    let _assignees_out = EnvGuard::set("FAKE_GH_ASSIGNEES_OUT", r#"[{"login":"alice"}]"#);
    let view = github::view("github", &github_origin(&fixture)).unwrap();
    let picker = assignees_action(row_by_id(&view, "pr-2"));
    let add = choice_by_label(picker, "alice")["id"]
        .as_str()
        .unwrap()
        .to_string();
    let _view_exit = EnvGuard::set("FAKE_GH_VIEW_EXIT", "1");
    let _view_err = EnvGuard::set("FAKE_GH_VIEW_ERR", "denied ghp_VIEWSECRET");
    fs::write(&fixture.log, "").unwrap();
    let mut params = action_params(&fixture, "assignees", Some("pr-2"));
    params["args"]["choice_id"] = json!(add);
    let refused = github::execute("assignees", &params).unwrap();
    assert_eq!(effect_types(&refused), ["notice"]);
    assert_eq!(refused["effects"][0]["tone"], "error");
    assert_eq!(
        refused["effects"][0]["text"],
        "Could not verify the assignees on PR #2; try again"
    );
    assert!(!refused.to_string().contains("ghp_VIEWSECRET"), "{refused}");
    let log = fs::read_to_string(&fixture.log).unwrap();
    assert!(!log.contains("pr edit"), "{log}");
    drop(_view_exit);
    drop(_view_err);

    // Fresh verification slower than the 10 s cap refuses instead of
    // spending the action budget.
    let _slow = EnvGuard::set("FAKE_GH_VIEW_SLEEP", "11");
    let started = std::time::Instant::now();
    let mut params = action_params(&fixture, "assignees", Some("pr-2"));
    params["args"]["choice_id"] = json!(add);
    let slow = github::execute("assignees", &params).unwrap();
    let elapsed = started.elapsed();
    assert!(
        elapsed < std::time::Duration::from_secs(13),
        "fresh verify must be capped: {elapsed:?}"
    );
    assert_eq!(effect_types(&slow), ["notice"]);
    assert_eq!(slow["effects"][0]["tone"], "error");
    assert_eq!(
        slow["effects"][0]["text"],
        "Could not verify the assignees on PR #2; try again"
    );
    let log = fs::read_to_string(&fixture.log).unwrap();
    assert!(!log.contains("pr edit"), "{log}");
}

#[test]
fn view_limits_keep_every_github_row_action() {
    let _lock = env_lock();
    let fixture = fixture();
    let _pr = EnvGuard::set("FAKE_GH_PR_OUT", pr_payload());
    let _issue = EnvGuard::set("FAKE_GH_ISSUE_OUT", issue_payload());
    let raw = github::view("github", &github_origin(&fixture)).unwrap();
    let mut view: rex_explorer_plugin_api::view::View = serde_json::from_value(raw).unwrap();
    let warnings = view.apply_limits();
    assert!(warnings.is_empty(), "{warnings:?}");
    let row = view
        .groups
        .iter()
        .flat_map(|group| group.rows.iter())
        .find(|row| row.id == "pr-3")
        .unwrap();
    let ids: Vec<&str> = row
        .actions
        .iter()
        .map(|action| action.id.as_str())
        .collect();
    assert_eq!(
        ids,
        [
            "open",
            "checkout",
            "comment",
            "close",
            "merge",
            "review",
            "labels",
            "assignees",
            "milestone"
        ]
    );
}

#[test]
fn milestone_picker_orders_current_first_excludes_closed_and_filters_invalid() {
    let _lock = env_lock();
    let fixture = fixture();
    let long_title = "a".repeat(257);
    let milestones_json = json!([
        {"title":"v2.0","state":"open"},
        {"title":"v1.0","state":"open"},
        {"title":"archived","state":"closed"},
        {"title":"legacy","state":"closed"},
        {"title":"-dash","state":"open"},
        {"title":"bad\u{0007}","state":"open"},
        {"title":"zero\u{200B}width","state":"open"},
        {"title": long_title, "state":"open"},
        {"title":"weird","state":"pending"}
    ])
    .to_string();
    let _milestones = EnvGuard::set("FAKE_GH_MILESTONES_OUT", milestones_json);
    let _pr = EnvGuard::set(
        "FAKE_GH_PR_OUT",
        single_pr_with_people(2, &[], &[], Some("legacy")),
    );
    let _issue = EnvGuard::set("FAKE_GH_ISSUE_OUT", "[]");
    let view = github::view("github", &github_origin(&fixture)).unwrap();
    let picker = milestone_action(row_by_id(&view, "pr-2"));
    assert_eq!(picker["label"], "Milestone on PR #2");
    assert_eq!(picker["key"], "i");
    let choices = picker["choices"].as_array().unwrap();
    let offered: Vec<&str> = choices
        .iter()
        .map(|choice| choice["label"].as_str().unwrap())
        .collect();
    assert_eq!(offered, ["legacy", "v1.0", "v2.0"]);
    for (index, choice) in choices.iter().enumerate() {
        let current = index == 0;
        assert_eq!(choice["subtitle"] == "current", current, "{choice}");
        let id = choice["id"].as_str().unwrap();
        assert!(is_valid_view_id(id), "{id}");
        assert!(id.starts_with(if current { "c:" } else { "s:" }), "{id}");
        assert_eq!(choice["confirm"]["danger"], false);
    }
    assert_eq!(
        choice_by_label(picker, "legacy")["confirm"]["title"],
        "Clear milestone `legacy` from PR #2?"
    );
    assert_eq!(
        choice_by_label(picker, "v1.0")["confirm"]["title"],
        "Set milestone `v1.0` on PR #2?"
    );
    assert!(choice_by_label(picker, "v1.0")["subtitle"].is_null());

    // Issue rows get the same picker with their own labels.
    let mut mode = action_params(&fixture, "mode", None);
    mode["args"]["choice_id"] = json!("issues");
    github::execute("mode", &mode).unwrap();
    let _issue_with_milestone = EnvGuard::set(
        "FAKE_GH_ISSUE_OUT",
        single_issue_with_people(10, &[], &[], Some("v1.0")),
    );
    let view = github::view("github", &github_origin(&fixture)).unwrap();
    let picker = milestone_action(row_by_id(&view, "issue-10"));
    assert_eq!(picker["label"], "Milestone on issue #10");
    let offered: Vec<&str> = picker["choices"]
        .as_array()
        .unwrap()
        .iter()
        .map(|choice| choice["label"].as_str().unwrap())
        .collect();
    assert_eq!(offered, ["v1.0", "v2.0"]);
}

#[test]
fn milestone_picker_caps_at_fifty_keeping_current() {
    let _lock = env_lock();
    let fixture = fixture();
    let milestones: Vec<Value> = (0..60)
        .map(|index| json!({ "title": format!("m{index:02}"), "state": "open" }))
        .collect();
    let _milestones = EnvGuard::set(
        "FAKE_GH_MILESTONES_OUT",
        Value::Array(milestones).to_string(),
    );
    let _pr = EnvGuard::set(
        "FAKE_GH_PR_OUT",
        single_pr_with_people(2, &[], &[], Some("zz-current")),
    );
    let _issue = EnvGuard::set("FAKE_GH_ISSUE_OUT", "[]");
    let view = github::view("github", &github_origin(&fixture)).unwrap();
    let picker = milestone_action(row_by_id(&view, "pr-2"));
    let choices = picker["choices"].as_array().unwrap();
    assert_eq!(choices.len(), 50);
    assert_eq!(choices[0]["label"], "zz-current");
    assert_eq!(choices[0]["subtitle"], "current");
    assert_eq!(choices[1]["label"], "m00");
    assert_eq!(choices[49]["label"], "m48");
    assert!(
        choices
            .iter()
            .all(|choice| is_valid_view_id(choice["id"].as_str().unwrap()))
    );
}

#[test]
fn milestone_action_sets_and_clears_on_prs_and_issues() {
    let _lock = env_lock();
    let fixture = fixture();
    let _milestones = EnvGuard::set(
        "FAKE_GH_MILESTONES_OUT",
        r#"[{"title":"v1.0 final","state":"open"},{"title":"v2.0","state":"open"},{"title":"legacy","state":"closed"}]"#,
    );
    let _pr = EnvGuard::set("FAKE_GH_PR_OUT", single_pr_with_people(2, &[], &[], None));
    let _issue = EnvGuard::set("FAKE_GH_ISSUE_OUT", "[]");
    let argv_out = fixture.data_dir.path().join("argv.out");
    let _argv = EnvGuard::set("FAKE_GH_ARGV_OUT", argv_out.to_string_lossy().to_string());

    let view = github::view("github", &github_origin(&fixture)).unwrap();
    let log = fs::read_to_string(&fixture.log).unwrap();
    assert!(
        log.lines().any(|line| {
            line == "api --hostname=github.com repos/owner/repo/milestones?state=all&per_page=100"
        }),
        "{log}"
    );
    let picker = milestone_action(row_by_id(&view, "pr-2"));
    let set_choice = choice_by_label(picker, "v1.0 final");
    let set_id = set_choice["id"].as_str().unwrap().to_string();

    // Set a milestone with spaces in the title as one argv element.
    let fresh = EnvGuard::set("FAKE_GH_VIEW_OUT", r#"{"milestone":null}"#);
    let uppercase_id = format!("{}{}", &set_id[..2], set_id[2..].to_ascii_uppercase());
    let mut params = action_params(&fixture, "milestone", Some("pr-2"));
    params["args"]["choice_id"] = json!(uppercase_id);
    fs::write(&argv_out, "").unwrap();
    fs::write(&fixture.log, "").unwrap();
    let result = github::execute("milestone", &params).unwrap();
    assert_eq!(effect_types(&result), ["notice", "refresh"], "{result}");
    assert_eq!(result["effects"][0]["tone"], "ok");
    assert_eq!(
        result["effects"][0]["text"],
        "Set milestone `v1.0 final` on PR #2"
    );
    assert_eq!(
        read_argv(&argv_out),
        [
            "pr",
            "edit",
            "2",
            "--milestone",
            "v1.0 final",
            "--repo=github.com/owner/repo"
        ]
    );
    let log = fs::read_to_string(&fixture.log).unwrap();
    assert!(
        log.lines()
            .any(|line| { line == "pr view 2 --json milestone --repo=github.com/owner/repo" }),
        "{log}"
    );
    assert_eq!(
        cache_file_names(&fixture),
        surviving_list_caches(),
        "milestone action drops rows and labels but keeps candidate lists"
    );
    drop(fresh);

    // Clear the item's current milestone.
    let _pr_with_milestone = EnvGuard::set(
        "FAKE_GH_PR_OUT",
        single_pr_with_people(2, &[], &[], Some("legacy")),
    );
    let view = github::view("github", &github_origin(&fixture)).unwrap();
    let picker = milestone_action(row_by_id(&view, "pr-2"));
    let clear_choice = choice_by_label(picker, "legacy");
    assert_eq!(clear_choice["subtitle"], "current");
    assert_eq!(
        clear_choice["confirm"]["title"],
        "Clear milestone `legacy` from PR #2?"
    );
    let fresh = EnvGuard::set("FAKE_GH_VIEW_OUT", r#"{"milestone":{"title":"legacy"}}"#);
    let mut params = action_params(&fixture, "milestone", Some("pr-2"));
    params["args"]["choice_id"] = clear_choice["id"].clone();
    fs::write(&argv_out, "").unwrap();
    let result = github::execute("milestone", &params).unwrap();
    assert_eq!(effect_types(&result), ["notice", "refresh"]);
    assert_eq!(
        result["effects"][0]["text"],
        "Cleared milestone `legacy` from PR #2"
    );
    assert_eq!(
        read_argv(&argv_out),
        [
            "pr",
            "edit",
            "2",
            "--remove-milestone",
            "--repo=github.com/owner/repo"
        ]
    );
    drop(fresh);

    // Issue rows use `gh issue edit` for set and clear.
    let mut mode = action_params(&fixture, "mode", None);
    mode["args"]["choice_id"] = json!("issues");
    github::execute("mode", &mode).unwrap();
    let _issue_open = EnvGuard::set(
        "FAKE_GH_ISSUE_OUT",
        single_issue_with_people(10, &[], &[], None),
    );
    let view = github::view("github", &github_origin(&fixture)).unwrap();
    let picker = milestone_action(row_by_id(&view, "issue-10"));
    let set_issue = choice_by_label(picker, "v1.0 final");
    let fresh = EnvGuard::set("FAKE_GH_VIEW_OUT", r#"{"milestone":null}"#);
    let mut params = action_params(&fixture, "milestone", Some("issue-10"));
    params["args"]["choice_id"] = set_issue["id"].clone();
    fs::write(&argv_out, "").unwrap();
    let result = github::execute("milestone", &params).unwrap();
    assert_eq!(effect_types(&result), ["notice", "refresh"]);
    assert_eq!(
        result["effects"][0]["text"],
        "Set milestone `v1.0 final` on issue #10"
    );
    assert_eq!(
        read_argv(&argv_out),
        [
            "issue",
            "edit",
            "10",
            "--milestone",
            "v1.0 final",
            "--repo=github.com/owner/repo"
        ]
    );
    drop(fresh);

    let _issue_with_milestone = EnvGuard::set(
        "FAKE_GH_ISSUE_OUT",
        single_issue_with_people(10, &[], &[], Some("legacy")),
    );
    let view = github::view("github", &github_origin(&fixture)).unwrap();
    let picker = milestone_action(row_by_id(&view, "issue-10"));
    let clear_issue = choice_by_label(picker, "legacy");
    let fresh = EnvGuard::set("FAKE_GH_VIEW_OUT", r#"{"milestone":{"title":"legacy"}}"#);
    let mut params = action_params(&fixture, "milestone", Some("issue-10"));
    params["args"]["choice_id"] = clear_issue["id"].clone();
    fs::write(&argv_out, "").unwrap();
    let result = github::execute("milestone", &params).unwrap();
    assert_eq!(effect_types(&result), ["notice", "refresh"]);
    assert_eq!(
        result["effects"][0]["text"],
        "Cleared milestone `legacy` from issue #10"
    );
    assert_eq!(
        read_argv(&argv_out),
        [
            "issue",
            "edit",
            "10",
            "--remove-milestone",
            "--repo=github.com/owner/repo"
        ]
    );
    drop(fresh);
}

#[test]
fn milestone_action_refuses_mismatch_free_text_uncached_and_unauthenticated() {
    let _lock = env_lock();
    let fixture = fixture();
    let _milestones = EnvGuard::set(
        "FAKE_GH_MILESTONES_OUT",
        r#"[{"title":"v1.0","state":"open"},{"title":"v2.0","state":"open"}]"#,
    );
    let _pr = EnvGuard::set("FAKE_GH_PR_OUT", single_pr_with_people(2, &[], &[], None));
    let _issue = EnvGuard::set("FAKE_GH_ISSUE_OUT", "[]");
    let view = github::view("github", &github_origin(&fixture)).unwrap();
    let picker = milestone_action(row_by_id(&view, "pr-2"));
    let set_id = choice_by_label(picker, "v1.0")["id"]
        .as_str()
        .unwrap()
        .to_string();
    fs::write(&fixture.log, "").unwrap();

    // Missing choice id.
    let params = action_params(&fixture, "milestone", Some("pr-2"));
    let missing = github::execute("milestone", &params).unwrap();
    assert_eq!(effect_types(&missing), ["notice"]);
    assert_eq!(missing["effects"][0]["tone"], "warn");
    assert_eq!(
        missing["effects"][0]["text"],
        "Choose a milestone from the picker"
    );

    // Free text and malformed ids never resolve to a title.
    for free in ["v1.0", "free text", "s:", "x:0000", ""] {
        let mut params = action_params(&fixture, "milestone", Some("pr-2"));
        params["args"]["choice_id"] = json!(free);
        let refused = github::execute("milestone", &params).unwrap();
        assert_eq!(refused["effects"][0]["tone"], "error", "{free:?}");
        assert_eq!(
            refused["effects"][0]["text"], "Unknown milestone; reopen the picker",
            "{free:?}"
        );
    }
    let fresh = EnvGuard::set("FAKE_GH_VIEW_OUT", r#"{"milestone":null}"#);
    let mut params = action_params(&fixture, "milestone", Some("pr-2"));
    params["args"]["choice_id"] = json!(format!("s:{}", "0".repeat(16)));
    let unknown = github::execute("milestone", &params).unwrap();
    assert_eq!(unknown["effects"][0]["tone"], "error", "{unknown}");
    assert_eq!(
        unknown["effects"][0]["text"],
        "That milestone is not in this repository's milestone list"
    );
    drop(fresh);

    // Set when the fresh state already carries the milestone.
    let fresh = EnvGuard::set("FAKE_GH_VIEW_OUT", r#"{"milestone":{"title":"v1.0"}}"#);
    let mut params = action_params(&fixture, "milestone", Some("pr-2"));
    params["args"]["choice_id"] = json!(set_id);
    let mismatch = github::execute("milestone", &params).unwrap();
    assert_eq!(effect_types(&mismatch), ["notice"]);
    assert_eq!(mismatch["effects"][0]["tone"], "warn");
    assert_eq!(
        mismatch["effects"][0]["text"],
        "The milestone on PR #2 changed; refresh and try again"
    );
    drop(fresh);

    // Clear when the fresh state no longer carries the milestone.
    let _pr_with_milestone = EnvGuard::set(
        "FAKE_GH_PR_OUT",
        single_pr_with_people(2, &[], &[], Some("v1.0")),
    );
    let view = github::view("github", &github_origin(&fixture)).unwrap();
    let picker = milestone_action(row_by_id(&view, "pr-2"));
    let clear_id = choice_by_label(picker, "v1.0")["id"]
        .as_str()
        .unwrap()
        .to_string();
    let fresh = EnvGuard::set("FAKE_GH_VIEW_OUT", r#"{"milestone":null}"#);
    let mut params = action_params(&fixture, "milestone", Some("pr-2"));
    params["args"]["choice_id"] = json!(clear_id);
    let mismatch = github::execute("milestone", &params).unwrap();
    assert_eq!(mismatch["effects"][0]["tone"], "warn");
    assert_eq!(
        mismatch["effects"][0]["text"],
        "The milestone on PR #2 changed; refresh and try again"
    );
    drop(fresh);

    // Rows missing from every cache refuse before any gh call.
    let mut params = action_params(&fixture, "milestone", Some("pr-999"));
    params["args"]["choice_id"] = json!(set_id);
    let missing_row = github::execute("milestone", &params).unwrap();
    assert_eq!(missing_row["effects"][0]["tone"], "warn");
    assert_eq!(
        missing_row["effects"][0]["text"],
        "PR #999 is not in this repository's view; refresh and try again"
    );
    let mut params = action_params(&fixture, "milestone", Some("discussion-5"));
    params["args"]["choice_id"] = json!(set_id);
    let unknown_row = github::execute("milestone", &params).unwrap();
    assert_eq!(unknown_row["effects"][0]["tone"], "error");
    assert_eq!(unknown_row["effects"][0]["text"], "Unknown row");

    // Host authentication is required.
    let _auth = EnvGuard::set("FAKE_GH_AUTH_EXIT", "1");
    let mut params = action_params(&fixture, "milestone", Some("pr-2"));
    params["args"]["choice_id"] = json!(set_id);
    let unauth = github::execute("milestone", &params).unwrap();
    assert_eq!(effect_types(&unauth), ["notice"]);
    assert_eq!(unauth["effects"][0]["tone"], "error");
    assert_eq!(unauth["effects"][0]["text"], "Run `gh auth login`");
    drop(_auth);

    let log = fs::read_to_string(&fixture.log).unwrap();
    assert!(!log.contains("pr edit"), "{log}");
    assert!(!log.contains("issue edit"), "{log}");

    // An empty repository milestone list with no current milestone refuses
    // with a warning; the picker offers no choices.
    let milestones_file = fixture
        .data_dir
        .path()
        .join("cache")
        .join(format!("{}-milestones.json", repo_key("repo")));
    fs::remove_file(&milestones_file).unwrap();
    let _pr_no_milestones =
        EnvGuard::set("FAKE_GH_PR_OUT", single_pr_with_people(2, &[], &[], None));
    let _empty = EnvGuard::set("FAKE_GH_MILESTONES_OUT", "[]");
    let view = github::view("github", &github_origin(&fixture)).unwrap();
    let picker = milestone_action(row_by_id(&view, "pr-2"));
    assert!(picker.get("choices").is_none(), "{picker}");
    let _fresh = EnvGuard::set("FAKE_GH_VIEW_OUT", r#"{"milestone":null}"#);
    let mut params = action_params(&fixture, "milestone", Some("pr-2"));
    params["args"]["choice_id"] = json!(format!("s:{}", "0".repeat(16)));
    let no_milestones = github::execute("milestone", &params).unwrap();
    assert_eq!(no_milestones["effects"][0]["tone"], "warn");
    assert_eq!(
        no_milestones["effects"][0]["text"],
        "This repository has no milestones"
    );
    let active_log = fs::read_to_string(&fixture.log).unwrap();
    assert!(!active_log.contains("pr edit"), "{active_log}");
}

#[test]
fn milestone_action_accepts_closed_rows_and_clears_item_milestone_missing_from_repo_list() {
    let _lock = env_lock();
    let fixture = fixture();
    let _milestones = EnvGuard::set(
        "FAKE_GH_MILESTONES_OUT",
        r#"[{"title":"v1.0","state":"open"}]"#,
    );
    let _pr = EnvGuard::set("FAKE_GH_PR_OUT", "[]");
    let _issue = EnvGuard::set("FAKE_GH_ISSUE_OUT", "[]");
    let _closed_pr = EnvGuard::set(
        "FAKE_GH_CLOSED_PR_OUT",
        single_pr_with_people(7, &[], &[], Some("mystery")),
    );
    let _closed_issue = EnvGuard::set("FAKE_GH_CLOSED_ISSUE_OUT", "[]");
    let argv_out = fixture.data_dir.path().join("argv.out");
    let _argv = EnvGuard::set("FAKE_GH_ARGV_OUT", argv_out.to_string_lossy().to_string());
    let mut mode = action_params(&fixture, "mode", None);
    mode["args"]["choice_id"] = json!("closed");
    github::execute("mode", &mode).unwrap();
    let view = github::view("github", &github_origin(&fixture)).unwrap();
    let picker = milestone_action(row_by_id(&view, "pr-7"));
    let offered: Vec<&str> = picker["choices"]
        .as_array()
        .unwrap()
        .iter()
        .map(|choice| choice["label"].as_str().unwrap())
        .collect();
    assert_eq!(offered, ["mystery", "v1.0"]);
    let clear = choice_by_label(picker, "mystery");
    assert_eq!(clear["subtitle"], "current");
    let fresh = EnvGuard::set("FAKE_GH_VIEW_OUT", r#"{"milestone":{"title":"mystery"}}"#);
    let mut params = action_params(&fixture, "milestone", Some("pr-7"));
    params["args"]["choice_id"] = clear["id"].clone();
    fs::write(&argv_out, "").unwrap();
    let result = github::execute("milestone", &params).unwrap();
    assert_eq!(effect_types(&result), ["notice", "refresh"]);
    assert_eq!(
        result["effects"][0]["text"],
        "Cleared milestone `mystery` from PR #7"
    );
    assert_eq!(
        read_argv(&argv_out),
        [
            "pr",
            "edit",
            "7",
            "--remove-milestone",
            "--repo=github.com/owner/repo"
        ]
    );
    drop(fresh);
}

#[test]
fn milestone_action_refuses_when_candidate_or_fresh_fetch_fails() {
    let _lock = env_lock();
    let fixture = fixture();
    let _pr = EnvGuard::set(
        "FAKE_GH_PR_OUT",
        single_pr_with_people(2, &[], &[], Some("legacy")),
    );
    let _issue = EnvGuard::set("FAKE_GH_ISSUE_OUT", "[]");

    // Candidate fetch failure leaves rows usable; a current milestone is still
    // offered for clearing, and sets still refuse with a redacted notice.
    let argv_out = fixture.data_dir.path().join("argv.out");
    let _argv = EnvGuard::set("FAKE_GH_ARGV_OUT", argv_out.to_string_lossy().to_string());
    let _milestones_exit = EnvGuard::set("FAKE_GH_MILESTONES_EXIT", "1");
    let _milestones_err = EnvGuard::set("FAKE_GH_MILESTONES_ERR", "denied ghp_MILESTONESECRET");
    let view = github::view("github", &github_origin(&fixture)).unwrap();
    assert_eq!(row_by_id(&view, "pr-2")["title"], "#2 Single PR");
    assert!(view["error_text"].is_null(), "{view}");
    let picker = milestone_action(row_by_id(&view, "pr-2"));
    let choices = picker["choices"].as_array().unwrap();
    assert_eq!(choices.len(), 1);
    assert_eq!(choices[0]["label"], "legacy");
    assert_eq!(choices[0]["subtitle"], "current");
    assert!(choices[0]["id"].as_str().unwrap().starts_with("c:"));
    let clear_choice = choices[0]["id"].clone();
    fs::write(&fixture.log, "").unwrap();
    let fresh_empty = EnvGuard::set("FAKE_GH_VIEW_OUT", r#"{"milestone":null}"#);
    let mut params = action_params(&fixture, "milestone", Some("pr-2"));
    params["args"]["choice_id"] = json!(format!("s:{}", "0".repeat(16)));
    let refused = github::execute("milestone", &params).unwrap();
    assert_eq!(effect_types(&refused), ["notice"]);
    assert_eq!(refused["effects"][0]["tone"], "error");
    let text = refused["effects"][0]["text"].as_str().unwrap();
    assert!(text.contains("Could not load milestones"), "{text}");
    assert!(
        !refused.to_string().contains("ghp_MILESTONESECRET"),
        "{refused}"
    );
    drop(fresh_empty);

    // Clearing resolves the title against the fresh item state, so it still
    // succeeds while the candidate fetch is failing.
    let fresh_legacy = EnvGuard::set("FAKE_GH_VIEW_OUT", r#"{"milestone":{"title":"legacy"}}"#);
    let mut params = action_params(&fixture, "milestone", Some("pr-2"));
    params["args"]["choice_id"] = clear_choice;
    fs::write(&argv_out, "").unwrap();
    let cleared = github::execute("milestone", &params).unwrap();
    assert_eq!(effect_types(&cleared), ["notice", "refresh"]);
    assert_eq!(cleared["effects"][0]["tone"], "ok");
    assert_eq!(
        cleared["effects"][0]["text"],
        "Cleared milestone `legacy` from PR #2"
    );
    assert_eq!(
        read_argv(&argv_out),
        [
            "pr",
            "edit",
            "2",
            "--remove-milestone",
            "--repo=github.com/owner/repo"
        ]
    );
    drop(fresh_legacy);
    let log = fs::read_to_string(&fixture.log).unwrap();
    assert!(!log.contains("--milestone"), "{log}");
    drop(_milestones_exit);
    drop(_milestones_err);

    // A successful candidate fetch caches the list; fresh verification then
    // fails with a redacted error.
    let _milestones_out = EnvGuard::set(
        "FAKE_GH_MILESTONES_OUT",
        r#"[{"title":"v1.0","state":"open"}]"#,
    );
    let view = github::view("github", &github_origin(&fixture)).unwrap();
    let picker = milestone_action(row_by_id(&view, "pr-2"));
    let set_id = choice_by_label(picker, "v1.0")["id"]
        .as_str()
        .unwrap()
        .to_string();
    let _view_exit = EnvGuard::set("FAKE_GH_VIEW_EXIT", "1");
    let _view_err = EnvGuard::set("FAKE_GH_VIEW_ERR", "denied ghp_VIEWSECRET");
    fs::write(&fixture.log, "").unwrap();
    let mut params = action_params(&fixture, "milestone", Some("pr-2"));
    params["args"]["choice_id"] = json!(set_id);
    let refused = github::execute("milestone", &params).unwrap();
    assert_eq!(effect_types(&refused), ["notice"]);
    assert_eq!(refused["effects"][0]["tone"], "error");
    assert_eq!(
        refused["effects"][0]["text"],
        "Could not verify the milestone on PR #2; try again"
    );
    assert!(!refused.to_string().contains("ghp_VIEWSECRET"), "{refused}");
    let log = fs::read_to_string(&fixture.log).unwrap();
    assert!(!log.contains("pr edit"), "{log}");
    drop(_view_exit);
    drop(_view_err);

    // Fresh verification slower than the 10 s cap refuses instead of
    // spending the action budget.
    let _slow = EnvGuard::set("FAKE_GH_VIEW_SLEEP", "11");
    let started = std::time::Instant::now();
    let mut params = action_params(&fixture, "milestone", Some("pr-2"));
    params["args"]["choice_id"] = json!(set_id);
    let slow = github::execute("milestone", &params).unwrap();
    let elapsed = started.elapsed();
    assert!(
        elapsed < std::time::Duration::from_secs(13),
        "fresh verify must be capped: {elapsed:?}"
    );
    assert_eq!(effect_types(&slow), ["notice"]);
    assert_eq!(slow["effects"][0]["tone"], "error");
    assert_eq!(
        slow["effects"][0]["text"],
        "Could not verify the milestone on PR #2; try again"
    );
    let log = fs::read_to_string(&fixture.log).unwrap();
    assert!(!log.contains("pr edit"), "{log}");
}

#[test]
fn milestone_clears_fresh_title_with_leading_dash_without_candidates() {
    let _lock = env_lock();
    let fixture = fixture();
    let _pr = EnvGuard::set(
        "FAKE_GH_PR_OUT",
        single_pr_with_people(2, &[], &[], Some("-dash")),
    );
    let _issue = EnvGuard::set("FAKE_GH_ISSUE_OUT", "[]");
    let _milestones_exit = EnvGuard::set("FAKE_GH_MILESTONES_EXIT", "1");
    let argv_out = fixture.data_dir.path().join("argv.out");
    let _argv = EnvGuard::set("FAKE_GH_ARGV_OUT", argv_out.to_string_lossy().to_string());
    let _fresh = EnvGuard::set("FAKE_GH_VIEW_OUT", r#"{"milestone":{"title":"-dash"}}"#);
    github::view("github", &github_origin(&fixture)).unwrap();

    let mut params = action_params(&fixture, "milestone", Some("pr-2"));
    params["args"]["choice_id"] = json!(format!("c:{}", "b693fbbf1c05e454"));
    fs::write(&argv_out, "").unwrap();
    let cleared = github::execute("milestone", &params).unwrap();
    assert_eq!(effect_types(&cleared), ["notice", "refresh"]);
    assert_eq!(cleared["effects"][0]["tone"], "ok");
    assert_eq!(
        cleared["effects"][0]["text"],
        "Cleared milestone `-dash` from PR #2"
    );
    assert_eq!(
        read_argv(&argv_out),
        [
            "pr",
            "edit",
            "2",
            "--remove-milestone",
            "--repo=github.com/owner/repo"
        ]
    );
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
    assert!(log.contains("--repo=github.com/org/repo"), "{log}");
    assert!(!log.contains("--repo=github.com/me/repo"), "{log}");
}
