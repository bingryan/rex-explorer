//! Behavior tests for the official plugins' actions and sections (V3).
//!
//! Renderable panel/page contributions are gone in V3 (spec §8.1): facts and
//! sections are the contribution surface, covered by `facts_sections.rs`.
//! These tests keep the action/execute contract intact and cover each
//! plugin's section payload with fixture repositories and fake CLIs.

use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::{Mutex, MutexGuard};

use serde_json::{Value, json};

use rex_explorer_official_plugins::{git, tasks};

static ENV_LOCK: Mutex<()> = Mutex::new(());

fn env_lock() -> MutexGuard<'static, ()> {
    ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

struct EnvGuard {
    key: &'static str,
    old: Option<String>,
}

impl EnvGuard {
    fn set(key: &'static str, value: &str) -> Self {
        let old = std::env::var(key).ok();
        // Test-only env mutation; callers hold ENV_LOCK.
        unsafe { std::env::set_var(key, value) };
        Self { key, old }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        // Test-only env mutation; the guard is used under ENV_LOCK.
        unsafe {
            match &self.old {
                Some(value) => std::env::set_var(self.key, value),
                None => std::env::remove_var(self.key),
            }
        }
    }
}

fn write_script(path: &Path, body: &str) {
    fs::write(path, body).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = fs::metadata(path).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(path, perms).unwrap();
    }
}

fn run_git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .expect("run git");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn init_repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    run_git(dir.path(), &["init", "-q", "-b", "main"]);
    run_git(dir.path(), &["config", "user.email", "test@example.com"]);
    run_git(dir.path(), &["config", "user.name", "Test User"]);
    fs::write(dir.path().join("README.md"), "hello\n").unwrap();
    run_git(dir.path(), &["add", "README.md"]);
    run_git(dir.path(), &["commit", "-q", "-m", "Initial commit"]);
    dir
}

fn context(root: &Path) -> Value {
    json!({ "context": { "root_path": root.to_string_lossy() } })
}

fn section_lines<'a>(payload: &'a Value, id: &str) -> Vec<&'a Value> {
    payload["sections"]
        .as_array()
        .expect("sections array")
        .iter()
        .find(|section| section["id"] == id)
        .unwrap_or_else(|| panic!("missing section {id}: {payload}"))["lines"]
        .as_array()
        .expect("lines array")
        .iter()
        .collect()
}

// ---------------------------------------------------------------- Git fixtures

#[test]
fn git_execute_status_and_fetch_messages() {
    let _lock = env_lock();
    let repo = init_repo();
    let status = git::execute(
        "git.action.status",
        &json!({ "args": { "root_path": repo.path().to_string_lossy() } }),
    )
    .expect("status execute");
    let message = status["message"].as_str().expect("status message");
    assert!(message.contains("branch main"), "status message: {message}");
    assert!(message.contains("clean"), "status message: {message}");

    fs::write(repo.path().join("README.md"), "dirty\n").unwrap();
    let status = git::execute(
        "git.action.status",
        &json!({ "args": { "root_path": repo.path().to_string_lossy() } }),
    )
    .unwrap();
    let message = status["message"].as_str().unwrap();
    assert!(message.contains("branch main"), "status message: {message}");
    assert!(message.contains("unstaged"), "status message: {message}");

    let fetched = git::execute(
        "git.action.fetch",
        &json!({ "args": { "root_path": repo.path().to_string_lossy() } }),
    )
    .expect("fetch execute");
    assert_eq!(fetched["message"], json!("fetch complete"));
}

#[test]
fn git_commands_disable_interactive_prompts() {
    let _lock = env_lock();
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("git.log");
    let fake = dir.path().join("fake-git");
    write_script(
        &fake,
        &format!(
            "#!/bin/sh\necho \"$GIT_TERMINAL_PROMPT|$GCM_INTERACTIVE $@\" >> '{}'\nexit 0\n",
            log.display()
        ),
    );
    let _env = EnvGuard::set("REX_EXPLORER_GIT_BIN", fake.to_str().unwrap());
    let fetched = git::execute(
        "git.action.fetch",
        &json!({ "args": { "root_path": dir.path().to_string_lossy() } }),
    )
    .unwrap();
    assert_eq!(fetched["message"], json!("fetch complete"));
    let logged = fs::read_to_string(&log).unwrap();
    let line = logged
        .lines()
        .find(|line| line.contains("fetch --all --prune"))
        .unwrap_or_else(|| panic!("no fetch in git log: {logged}"));
    assert!(
        line.starts_with("0|never "),
        "git must run non-interactively, log: {line}"
    );
}

#[test]
fn git_hanging_command_times_out_with_message() {
    let _lock = env_lock();
    let dir = tempfile::tempdir().unwrap();
    let fake = dir.path().join("fake-git");
    write_script(&fake, "#!/bin/sh\nsleep 30\n");
    let _env = EnvGuard::set("REX_EXPLORER_GIT_BIN", fake.to_str().unwrap());
    let started = std::time::Instant::now();
    let status = git::execute(
        "git.action.status",
        &json!({ "args": { "root_path": dir.path().to_string_lossy() } }),
    )
    .unwrap();
    assert_eq!(status["message"], json!("git timed out"));
    assert!(
        started.elapsed() < std::time::Duration::from_secs(6),
        "git read should be bounded"
    );
}

// ---------------------------------------------------------------- Git facts

#[test]
fn git_facts_single_repo_reports_branch_dirty_and_last_commit() {
    let _lock = env_lock();
    let repo = init_repo();
    fs::write(repo.path().join("README.md"), "changed\n").unwrap();
    fs::write(repo.path().join("new.txt"), "new\n").unwrap();

    let payload = git::facts(&context(repo.path()));
    let facts = payload["facts"].as_array().expect("facts array");
    assert_eq!(facts.len(), 2, "status + repo_status facts: {payload}");

    assert_eq!(facts[0]["id"], "git.status_line");
    assert_eq!(
        facts[0]["subtitle_parts"],
        json!(["main", "2 modified"]),
        "{payload}"
    );
    let details = facts[0]["detail_parts"].as_array().unwrap();
    assert_eq!(details[0], "1 repo");
    let last = details[1].as_str().unwrap();
    assert!(last.starts_with("last commit "), "{last}");
    assert!(last.contains("Initial commit"), "{last}");

    assert_eq!(facts[1]["id"], "git.repo_status");
    let record: Value =
        serde_json::from_str(facts[1]["detail_parts"][0].as_str().unwrap()).unwrap();
    assert_eq!(
        record["name"],
        repo.path().file_name().unwrap().to_string_lossy().as_ref()
    );
    assert_eq!(record["branch"], "main");
    assert_eq!(record["dirty"], 2);
    assert!(record["ahead"].is_null(), "{record}");
    assert!(record["behind"].is_null(), "{record}");
}

#[test]
fn git_facts_clean_repo_and_detached_head_are_graceful() {
    let _lock = env_lock();
    let repo = init_repo();
    let payload = git::facts(&context(repo.path()));
    assert_eq!(
        payload["facts"][0]["subtitle_parts"],
        json!(["main", "clean"])
    );

    run_git(repo.path(), &["checkout", "-q", "--detach", "HEAD"]);
    let payload = git::facts(&context(repo.path()));
    let branch = payload["facts"][0]["subtitle_parts"][0].as_str().unwrap();
    assert!(
        branch.contains("detached"),
        "detached label should be explicit: {branch}"
    );
}

#[test]
fn git_facts_report_ahead_against_upstream() {
    let _lock = env_lock();
    let repo = init_repo();
    let remote = tempfile::tempdir().unwrap();
    run_git(remote.path(), &["init", "-q", "--bare", "-b", "main"]);
    run_git(
        repo.path(),
        &["remote", "add", "origin", remote.path().to_str().unwrap()],
    );
    run_git(repo.path(), &["push", "-q", "-u", "origin", "main"]);
    fs::write(repo.path().join("second.txt"), "two\n").unwrap();
    run_git(repo.path(), &["add", "second.txt"]);
    run_git(repo.path(), &["commit", "-q", "-m", "Second"]);

    let payload = git::facts(&context(repo.path()));
    let subtitle = payload["facts"][0]["subtitle_parts"].as_array().unwrap();
    assert!(subtitle.contains(&json!("1 ahead")), "{payload}");
}

#[test]
fn git_facts_non_repo_and_missing_root_are_empty() {
    let _lock = env_lock();
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(git::facts(&context(dir.path()))["facts"], json!([]));
    assert_eq!(
        git::facts(&json!({ "context": { "root_path": "/definitely/not/here" } }))["facts"],
        json!([])
    );
    assert_eq!(git::facts(&json!({}))["facts"], json!([]));
}

#[test]
fn git_facts_detect_child_repositories_sorted_and_capped() {
    let _lock = env_lock();
    let project = tempfile::tempdir().unwrap();
    // Two child repos, created in reverse order: facts must be sorted by name.
    for name in ["zeta", "alpha"] {
        let child = project.path().join(name);
        fs::create_dir_all(&child).unwrap();
        run_git(&child, &["init", "-q", "-b", "main"]);
        run_git(&child, &["config", "user.email", "test@example.com"]);
        run_git(&child, &["config", "user.name", "Test User"]);
        fs::write(child.join("f.txt"), "x\n").unwrap();
        run_git(&child, &["add", "f.txt"]);
        run_git(&child, &["commit", "-q", "-m", "init"]);
    }

    let payload = git::facts(&context(project.path()));
    let facts = payload["facts"].as_array().unwrap();
    assert_eq!(facts[0]["subtitle_parts"][0], "main");
    assert_eq!(facts[0]["detail_parts"][0], "2 repos");
    let names: Vec<String> = facts[1]["detail_parts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|part| {
            serde_json::from_str::<Value>(part.as_str().unwrap()).unwrap()["name"]
                .as_str()
                .unwrap()
                .to_string()
        })
        .collect();
    assert_eq!(names, ["alpha", "zeta"], "{payload}");
}

#[test]
fn git_sections_render_one_line_per_repository() {
    let _lock = env_lock();
    let repo = init_repo();
    fs::write(repo.path().join("README.md"), "changed\n").unwrap();

    let payload = git::sections(&context(repo.path()));
    let sections = payload["sections"].as_array().unwrap();
    assert_eq!(sections.len(), 1);
    assert_eq!(sections[0]["id"], "git.repositories");
    assert_eq!(sections[0]["title"], "Git");
    assert_eq!(sections[0]["priority"], git::CONTRIBUTION_PRIORITY);
    let lines = section_lines(&payload, "git.repositories");
    assert_eq!(lines.len(), 1);
    assert_eq!(
        lines[0]["label"],
        repo.path().file_name().unwrap().to_string_lossy().as_ref()
    );
    assert_eq!(lines[0]["value"], "main · 1 modified");
    assert_eq!(lines[0]["status"], "warning");

    run_git(repo.path(), &["checkout", "--", "README.md"]);
    let clean = git::sections(&context(repo.path()));
    assert_eq!(section_lines(&clean, "git.repositories")[0]["status"], "ok");
}

#[test]
fn git_sections_empty_for_non_repo_and_missing_root() {
    let _lock = env_lock();
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(git::sections(&context(dir.path()))["sections"], json!([]));
    assert_eq!(git::sections(&json!({}))["sections"], json!([]));
}

// --------------------------------------------------------------- Tasks fixtures

fn write_tasks(root: &Path, body: &str) {
    fs::write(root.join("rex-explorer.toml"), body).unwrap();
}

#[test]
fn tasks_sections_list_tasks_sorted_with_commands() {
    let dir = tempfile::tempdir().unwrap();
    write_tasks(
        dir.path(),
        "[project.tasks]\ntest = \"cargo test\"\nbuild = \"cargo build\"\ndev = \"cargo run\"\n",
    );
    let payload = tasks::sections(&context(dir.path()));
    let sections = payload["sections"].as_array().unwrap();
    assert_eq!(sections.len(), 1);
    assert_eq!(sections[0]["id"], "tasks.list");
    assert_eq!(sections[0]["priority"], tasks::CONTRIBUTION_PRIORITY);
    let lines = section_lines(&payload, "tasks.list");
    let rendered: Vec<(&str, &str)> = lines
        .iter()
        .map(|line| {
            (
                line["label"].as_str().unwrap(),
                line["value"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        rendered,
        [
            ("build", "cargo build"),
            ("dev", "cargo run"),
            ("test", "cargo test")
        ]
    );
    assert!(lines.iter().all(|line| line["status"] == "ok"));
}

#[test]
fn tasks_sections_fall_back_to_commands_table() {
    let dir = tempfile::tempdir().unwrap();
    write_tasks(dir.path(), "[project.commands]\ndev = \"echo hi\"\n");
    let payload = tasks::sections(&context(dir.path()));
    assert_eq!(section_lines(&payload, "tasks.list")[0]["value"], "echo hi");
}

#[test]
fn tasks_sections_empty_for_missing_invalid_or_absent_config() {
    let missing = tempfile::tempdir().unwrap();
    assert_eq!(
        tasks::sections(&context(missing.path()))["sections"],
        json!([])
    );

    let no_table = tempfile::tempdir().unwrap();
    write_tasks(no_table.path(), "[project]\nname = \"x\"\n");
    assert_eq!(
        tasks::sections(&context(no_table.path()))["sections"],
        json!([])
    );

    let invalid = tempfile::tempdir().unwrap();
    write_tasks(invalid.path(), "[project.tasks\nbroken");
    assert_eq!(
        tasks::sections(&context(invalid.path()))["sections"],
        json!([])
    );

    assert_eq!(tasks::sections(&json!({}))["sections"], json!([]));
}

#[test]
fn tasks_sections_never_execute_commands() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("marker");
    write_tasks(
        dir.path(),
        &format!("[project.tasks]\nmark = \"touch '{}'\"\n", marker.display()),
    );
    let _ = tasks::sections(&context(dir.path()));
    assert!(!marker.exists(), "sections must not execute tasks");
}

#[test]
fn tasks_execute_requires_button_id_and_runs_selected_task() {
    let dir = tempfile::tempdir().unwrap();
    write_tasks(
        dir.path(),
        "[project.tasks]\nok = \"echo hi\"\nbad = \"echo boom >&2; exit 3\"\nstdout_only = \"echo out-msg; exit 2\"\n",
    );
    let root = dir.path().to_string_lossy().to_string();

    let missing = tasks::execute(
        "tasks.action.run",
        &json!({ "args": { "root_path": root } }),
    )
    .unwrap();
    assert_eq!(
        missing["message"].as_str(),
        Some("select a task from the Tasks section")
    );

    let unknown = tasks::execute(
        "tasks.action.run",
        &json!({ "args": { "root_path": root, "button_id": "task:nope" } }),
    )
    .unwrap();
    assert!(unknown["message"].as_str().unwrap().contains("nope"));

    let ok = tasks::execute(
        "tasks.action.run",
        &json!({ "args": { "root_path": root, "button_id": "task:ok" } }),
    )
    .unwrap();
    assert_eq!(ok["message"], json!("task ok succeeded"));

    let bad = tasks::execute(
        "tasks.action.run",
        &json!({ "args": { "root_path": root, "button_id": "task:bad" } }),
    )
    .unwrap();
    let message = bad["message"].as_str().unwrap();
    assert!(
        message.contains("task bad failed (exit 3)"),
        "message: {message}"
    );
    assert!(message.contains("boom"), "message: {message}");

    let stdout_only = tasks::execute(
        "tasks.action.run",
        &json!({ "args": { "root_path": root, "button_id": "task:stdout_only" } }),
    )
    .unwrap();
    let message = stdout_only["message"].as_str().unwrap();
    assert!(message.contains("failed (exit 2)"), "message: {message}");
    assert!(message.contains("out-msg"), "message: {message}");
}

#[test]
fn tasks_long_running_task_times_out_and_kills_its_process_group() {
    let dir = tempfile::tempdir().unwrap();
    let parent_pid = dir.path().join("parent.pid");
    let child_pid = dir.path().join("child.pid");
    write_tasks(
        dir.path(),
        &format!(
            "[project.tasks]\nslow = \"echo $$ > '{}'; sleep 30 & echo $! > '{}'; wait\"\n",
            parent_pid.display(),
            child_pid.display()
        ),
    );
    let started = std::time::Instant::now();
    let result = tasks::execute(
        "tasks.action.run",
        &json!({
            "args": {
                "root_path": dir.path().to_string_lossy(),
                "button_id": "task:slow"
            }
        }),
    )
    .unwrap();
    let elapsed = started.elapsed();
    assert_eq!(
        result["message"],
        json!("task slow timed out after 6s and was stopped"),
        "result: {result}"
    );
    assert!(
        elapsed < std::time::Duration::from_secs(10),
        "wait window should be bounded, took {elapsed:?}"
    );
    let pid = |path: &Path| -> i32 {
        fs::read_to_string(path)
            .unwrap_or_else(|e| panic!("missing {}: {e}", path.display()))
            .trim()
            .parse()
            .expect("numeric pid")
    };
    let mut pids = vec![pid(&parent_pid), pid(&child_pid)];
    // SIGKILL is delivered asynchronously; give the kernel a moment to reap
    // the killed group before asserting no process survives.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    loop {
        pids.retain(|&p| {
            Command::new("kill")
                .arg("-0")
                .arg(p.to_string())
                .stderr(std::process::Stdio::null())
                .status()
                .map(|status| status.success())
                .unwrap_or(false)
        });
        if pids.is_empty() || std::time::Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(
        pids.is_empty(),
        "task timeout must kill the whole process group; still alive: {pids:?}"
    );
}

#[test]
fn tasks_execute_runs_in_project_root() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("sentinel.txt"), "here").unwrap();
    write_tasks(
        dir.path(),
        "[project.tasks]\ncheck = \"test -f sentinel.txt\"\n",
    );
    let result = tasks::execute(
        "tasks.action.run",
        &json!({
            "args": {
                "root_path": dir.path().to_string_lossy(),
                "button_id": "task:check"
            }
        }),
    )
    .unwrap();
    assert_eq!(result["message"], json!("task check succeeded"));
}
