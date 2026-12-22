use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rex_explorer_cli::git_workspace::branch_action::BranchAction;
use rex_explorer_cli::git_workspace::socket::{
    self, ControlMessage, ControlRequest, NavigateTarget,
};
use rex_explorer_cli::git_workspace::stash_action::StashAction;
use rex_explorer_cli::git_workspace::state::Side;
use rex_explorer_core::git::repo::{Oid, discover};
use serde_json::{Value, json};

static ENV_LOCK: Mutex<()> = Mutex::new(());

fn bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_rex-explorer"))
}

fn unique_suffix() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos()
}

fn git_available() -> bool {
    Command::new("git")
        .arg("--version")
        .output()
        .map(|out| out.status.success())
        .unwrap_or(false)
}

fn init_repo(dir: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    let out = Command::new("git")
        .current_dir(dir)
        .args(["init", "-q", "-b", "main"])
        .output()
        .expect("git spawns");
    assert!(out.status.success(), "git init failed: {out:?}");
}

fn view_fixture(block_id: &str, state: Option<&str>) -> Value {
    json!({
        "active_window_id": "window:w1",
        "windows": [{
            "window_id": "window:w1",
            "layers": [
                {
                    "layer_id": "layer:tiled",
                    "kind": "tiled",
                    "bounds": [0, 0, 1, 1],
                    "blocks": [{"block_id": "block:term", "label": "shell"}]
                },
                {
                    "layer_id": "layer:git",
                    "kind": "floating",
                    "state": state,
                    "bounds": [0.14, 0.08, 0.58, 0.8],
                    "blocks": [{"block_id": block_id, "label": "rex-explorer git"}]
                }
            ]
        }]
    })
}

fn fake_rex(dir: &Path, view: &Value, log: &Path) -> PathBuf {
    let view_path = dir.join("view.json");
    std::fs::write(&view_path, view.to_string()).unwrap();
    let script = dir.join("fake-rex");
    let body = format!(
        r#"#!/bin/sh
log={log:?}
for a in "$@"; do printf '%s\n' "$a" >> "$log"; done
printf '%s\n' '---' >> "$log"
case " $* " in
  *" session.view "*) cat {view:?} ;;
  *" session.set_layer_state "*) printf '{{"revision":2}}\n' ;;
  *" session.new_layer "*) printf '{{"layer_id":"layer:new","block_ids":["block:new"],"revision":2}}\n' ;;
  *) printf '{{}}\n' ;;
esac
"#,
        log = log.display().to_string(),
        view = view_path.display().to_string(),
    );
    let tmp = dir.join("fake-rex.tmp");
    let mut file = std::fs::File::create(&tmp).unwrap();
    std::io::Write::write_all(&mut file, body.as_bytes()).unwrap();
    file.sync_all().unwrap();
    drop(file);
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::rename(&tmp, &script).unwrap();
    script
}

struct Fixture {
    _tmp: tempfile::TempDir,
    repo: PathBuf,
    home: PathBuf,
    log: PathBuf,
    rex: PathBuf,
    xdg_runtime: PathBuf,
    runtime: PathBuf,
}

fn fixture(block_id: &str, state: Option<&str>, view: Option<Value>) -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    init_repo(&repo);
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let log = tmp.path().join("rex.log");
    let view = view.unwrap_or_else(|| view_fixture(block_id, state));
    let rex = fake_rex(tmp.path(), &view, &log);
    // Keep the runtime path short: the control socket must fit in `sun_path`
    // (104 bytes on macOS), and `tempdir()/runtime/rex-explorer/g-*.sock` is
    // already over the limit.
    let xdg_runtime = tmp.path().to_path_buf();
    std::fs::set_permissions(&xdg_runtime, std::fs::Permissions::from_mode(0o700)).unwrap();
    let runtime = xdg_runtime.join("rex-explorer");
    socket::ensure_private_dir(&runtime).unwrap();
    Fixture {
        _tmp: tmp,
        repo,
        home,
        log,
        rex,
        xdg_runtime,
        runtime,
    }
}

fn command(fx: &Fixture, args: &[&str]) -> Command {
    let mut cmd = bin();
    cmd.env("REX_EXPLORER_REX_BIN", &fx.rex)
        .env("HOME", &fx.home)
        .env("XDG_RUNTIME_DIR", &fx.xdg_runtime)
        .env_remove("XDG_DATA_HOME")
        .env_remove("REX_EXPLORER_DRAG_TRACE")
        .args(args);
    cmd
}

fn log_text(fx: &Fixture) -> String {
    std::fs::read_to_string(&fx.log).unwrap_or_default()
}

fn expect_control_message(
    rx: &std::sync::mpsc::Receiver<ControlMessage>,
    child: Option<&mut std::process::Child>,
    fx: &Fixture,
    block_id: &str,
    context: &str,
) -> ControlMessage {
    match rx.recv_timeout(Duration::from_secs(30)) {
        Ok(message) => message,
        Err(err) => {
            let mut details = format!(
                "{context} (block {block_id}): {err}; rex log:\n{}",
                log_text(fx)
            );
            if let Some(child) = child {
                let _ = child.kill();
                let status = child.wait();
                let mut stdout = String::new();
                let mut stderr = String::new();
                if let Some(mut out) = child.stdout.take() {
                    use std::io::Read;
                    let _ = out.read_to_string(&mut stdout);
                }
                if let Some(mut out) = child.stderr.take() {
                    use std::io::Read;
                    let _ = out.read_to_string(&mut stderr);
                }
                details.push_str(&format!(
                    "\nchild status: {status:?}\nstdout:\n{stdout}\nstderr:\n{stderr}"
                ));
            }
            panic!("{details}");
        }
    }
}

fn data_root(home: &Path) -> PathBuf {
    if cfg!(target_os = "macos") {
        home.join("Library/Application Support/rex-explorer")
    } else {
        home.join(".local/share/rex-explorer")
    }
}

fn view_with_sidebar(sidebar: Option<[f64; 4]>) -> Value {
    let mut blocks = vec![json!({"block_id": "block:term", "label": "shell"})];
    let mut layout = json!({
        "rect": [0, 0, 1, 1],
        "block_id": "block:term"
    });
    if let Some(rect) = sidebar {
        blocks.push(json!({
            "block_id": "block:panel",
            "label": "rex-explorer panel"
        }));
        layout = json!({
            "rect": [0, 0, 1, 1],
            "split": {
                "direction": "horizontal",
                "ratio": 0.72,
                "before": {
                    "rect": [0, 0, 1.0 - rect[2], 1],
                    "block_id": "block:term"
                },
                "after": {
                    "rect": rect,
                    "block_id": "block:panel"
                }
            }
        });
    }
    json!({
        "active_window_id": "window:w1",
        "windows": [{
            "window_id": "window:w1",
            "layers": [{
                "layer_id": "layer:tiled",
                "kind": "tiled",
                "bounds": [0, 0, 1, 1],
                "layout": layout,
                "blocks": blocks
            }]
        }]
    })
}

fn new_layer_request(fx: &Fixture) -> Value {
    let log = log_text(fx);
    let mut lines = log.lines();
    while let Some(line) = lines.next() {
        if line == "session.new_layer" {
            let args = lines.next().expect("new_layer args after method");
            return serde_json::from_str(args).expect("new_layer args JSON");
        }
    }
    panic!("no session.new_layer call in log: {log}");
}

fn open_new_layer_with_view(sidebar: Option<[f64; 4]>) -> (Fixture, Value) {
    let block_id = format!("block:git-open-bounds-{}", unique_suffix());
    let fx = fixture(&block_id, None, Some(view_with_sidebar(sidebar)));
    let out = command(
        &fx,
        &[
            "git-workspace-open",
            "--session",
            "session:test",
            "--repo",
            fx.repo.to_str().unwrap(),
            "--format",
            "json",
        ],
    )
    .output()
    .unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let request = new_layer_request(&fx);
    let _ = std::fs::remove_file(socket::state_path_in(&fx.runtime, "block:new"));
    (fx, request)
}

#[test]
fn git_workspace_open_default_bounds_avoid_right_sidebar() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if !git_available() {
        return;
    }
    let (_fx, request) = open_new_layer_with_view(Some([0.72, 0.0, 0.28, 1.0]));
    assert_eq!(request["bounds"], json!([0.02, 0.06, 0.68, 0.84]));
}

#[test]
fn git_workspace_open_default_bounds_avoid_left_sidebar() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if !git_available() {
        return;
    }
    let (_fx, request) = open_new_layer_with_view(Some([0.0, 0.0, 0.28, 1.0]));
    assert_eq!(request["bounds"], json!([0.30, 0.06, 0.68, 0.84]));
}

#[test]
fn git_workspace_open_default_bounds_center_without_sidebar() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if !git_available() {
        return;
    }
    let (_fx, request) = open_new_layer_with_view(None);
    assert_eq!(request["bounds"], json!([0.16, 0.06, 0.68, 0.84]));
}

#[test]
fn git_workspace_open_default_bounds_clamp_an_extra_wide_sidebar() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if !git_available() {
        return;
    }
    let (_fx, right) = open_new_layer_with_view(Some([0.60, 0.0, 0.40, 1.0]));
    assert_eq!(right["bounds"], json!([0.0, 0.06, 0.68, 0.84]));
    let (_fx, left) = open_new_layer_with_view(Some([0.0, 0.0, 0.40, 1.0]));
    assert_eq!(left["bounds"], json!([0.32, 0.06, 0.68, 0.84]));
}

#[test]
fn git_workspace_open_saved_bounds_win_over_sidebar_rule() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if !git_available() {
        return;
    }
    let block_id = format!("block:git-open-saved-{}", unique_suffix());
    let fx = fixture(
        &block_id,
        None,
        Some(view_with_sidebar(Some([0.72, 0.0, 0.28, 1.0]))),
    );
    let dir = data_root(&fx.home);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("git-workspace-bounds.json"),
        r#"{"bounds":[0.2,0.1,0.5,0.6]}"#,
    )
    .unwrap();
    let out = command(
        &fx,
        &[
            "git-workspace-open",
            "--session",
            "session:test",
            "--repo",
            fx.repo.to_str().unwrap(),
            "--format",
            "json",
        ],
    )
    .output()
    .unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let request = new_layer_request(&fx);
    assert_eq!(request["bounds"], json!([0.2, 0.1, 0.5, 0.6]));
    let _ = std::fs::remove_file(socket::state_path_in(&fx.runtime, "block:new"));
}

#[test]
fn git_workspace_open_invalid_saved_bounds_fall_back_to_sidebar_rule() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if !git_available() {
        return;
    }
    let block_id = format!("block:git-open-bad-saved-{}", unique_suffix());
    let fx = fixture(
        &block_id,
        None,
        Some(view_with_sidebar(Some([0.72, 0.0, 0.28, 1.0]))),
    );
    let dir = data_root(&fx.home);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("git-workspace-bounds.json"), "not json").unwrap();
    let out = command(
        &fx,
        &[
            "git-workspace-open",
            "--session",
            "session:test",
            "--repo",
            fx.repo.to_str().unwrap(),
            "--format",
            "json",
        ],
    )
    .output()
    .unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let request = new_layer_request(&fx);
    assert_eq!(request["bounds"], json!([0.02, 0.06, 0.68, 0.84]));
    let _ = std::fs::remove_file(socket::state_path_in(&fx.runtime, "block:new"));
}

#[test]
fn git_workspace_open_reuses_a_minimized_layer() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if !git_available() {
        return;
    }
    let block_id = format!("block:git-open-min-{}", unique_suffix());
    let fx = fixture(&block_id, Some("minimized"), None);
    socket::write_owner_state_in(&fx.runtime, &block_id, "window:w1", &fx.repo).unwrap();
    let (tx, rx) = std::sync::mpsc::channel::<ControlMessage>();
    let server =
        socket::ControlServer::bind_at(socket::socket_path_in(&fx.runtime, &block_id), tx).unwrap();

    let mut child = command(
        &fx,
        &[
            "git-workspace-open",
            "--session",
            "session:test",
            "--repo",
            fx.repo.to_str().unwrap(),
            "--format",
            "json",
        ],
    )
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .spawn()
    .unwrap();
    let message = expect_control_message(
        &rx,
        Some(&mut child),
        &fx,
        &block_id,
        "navigate request reached the socket",
    );
    let expected_root = discover(&fx.repo).unwrap().root;
    match message.request {
        ControlRequest::Navigate(nav) => {
            assert_eq!(nav.repo.root, expected_root);
            assert_eq!(
                nav.target,
                NavigateTarget::Changes {
                    file: None,
                    side: Side::Unstaged
                }
            );
        }
        other => panic!("expected navigate, got {other:?}"),
    }
    let _ = message.reply.send(Ok(()));
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let value: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        value,
        json!({"layer_id": "layer:git", "block_id": block_id, "created": false})
    );
    let log = log_text(&fx);
    assert!(
        log.contains("-s\nsession:test\napi\ncall\nsession.set_layer_state\n"),
        "set_layer_state must pass -s session: {log}"
    );
    assert!(log.contains("\"state\":\"normal\""), "{log}");
    assert!(log.contains("\"focus\":true"), "{log}");
    drop(server);
    let _ = std::fs::remove_file(socket::state_path_in(&fx.runtime, &block_id));
}

#[test]
fn git_workspace_open_reuses_a_normal_layer_and_navigates() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if !git_available() {
        return;
    }
    let block_id = format!("block:git-open-normal-{}", unique_suffix());
    let fx = fixture(&block_id, None, None);
    socket::write_owner_state_in(&fx.runtime, &block_id, "window:w1", &fx.repo).unwrap();
    let (tx, rx) = std::sync::mpsc::channel::<ControlMessage>();
    let server =
        socket::ControlServer::bind_at(socket::socket_path_in(&fx.runtime, &block_id), tx).unwrap();
    let sha = "0123456789abcdef0123456789abcdef01234567";

    let mut child = command(
        &fx,
        &[
            "git-workspace-open",
            "--session",
            "session:test",
            "--repo",
            fx.repo.to_str().unwrap(),
            "--view",
            "graph",
            "--sha",
            sha,
            "--format",
            "json",
        ],
    )
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .spawn()
    .unwrap();
    let message = expect_control_message(
        &rx,
        Some(&mut child),
        &fx,
        &block_id,
        "navigate request reached the socket",
    );
    match message.request {
        ControlRequest::Navigate(nav) => assert_eq!(
            nav.target,
            NavigateTarget::Graph {
                selected: Some(Oid::new(sha).unwrap())
            }
        ),
        other => panic!("expected navigate, got {other:?}"),
    }
    let _ = message.reply.send(Ok(()));
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let value: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(value["layer_id"], "layer:git");
    assert_eq!(value["block_id"], block_id);
    assert_eq!(value["created"], false);
    let log = log_text(&fx);
    assert!(log.contains("session.set_layer_state"), "{log}");
    assert!(log.contains("\"focus\":true"), "{log}");
    drop(server);
    let _ = std::fs::remove_file(socket::state_path_in(&fx.runtime, &block_id));
}

#[test]
fn git_workspace_open_reuses_layer_for_worktree_remove() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if !git_available() {
        return;
    }
    let block_id = format!("block:git-open-wt-remove-{}", unique_suffix());
    let fx = fixture(&block_id, None, None);
    socket::write_owner_state_in(&fx.runtime, &block_id, "window:w1", &fx.repo).unwrap();
    let (tx, rx) = std::sync::mpsc::channel::<ControlMessage>();
    let server =
        socket::ControlServer::bind_at(socket::socket_path_in(&fx.runtime, &block_id), tx).unwrap();
    let worktree = fx.repo.join("wt-feature");

    let mut child = command(
        &fx,
        &[
            "git-workspace-open",
            "--session",
            "session:test",
            "--repo",
            fx.repo.to_str().unwrap(),
            "--view",
            "worktrees",
            "--worktree",
            worktree.to_str().unwrap(),
            "--worktree-action",
            "remove",
            "--format",
            "json",
        ],
    )
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .spawn()
    .unwrap();
    let message = expect_control_message(
        &rx,
        Some(&mut child),
        &fx,
        &block_id,
        "navigate request reached the socket",
    );
    match message.request {
        ControlRequest::Navigate(nav) => assert_eq!(
            nav.target,
            NavigateTarget::Worktrees {
                path: Some(worktree.clone()),
                action: Some(rex_explorer_cli::git_workspace::socket::WorktreeTargetAction::Remove),
            }
        ),
        other => panic!("expected navigate, got {other:?}"),
    }
    let _ = message.reply.send(Ok(()));
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    drop(server);
    let _ = std::fs::remove_file(socket::state_path_in(&fx.runtime, &block_id));
}

#[test]
fn git_workspace_open_reuses_layer_for_worktree_new() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if !git_available() {
        return;
    }
    let block_id = format!("block:git-open-wt-new-{}", unique_suffix());
    let fx = fixture(&block_id, None, None);
    socket::write_owner_state_in(&fx.runtime, &block_id, "window:w1", &fx.repo).unwrap();
    let (tx, rx) = std::sync::mpsc::channel::<ControlMessage>();
    let server =
        socket::ControlServer::bind_at(socket::socket_path_in(&fx.runtime, &block_id), tx).unwrap();

    let mut child = command(
        &fx,
        &[
            "git-workspace-open",
            "--session",
            "session:test",
            "--repo",
            fx.repo.to_str().unwrap(),
            "--view",
            "worktrees",
            "--worktree-action",
            "new",
            "--format",
            "json",
        ],
    )
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .spawn()
    .unwrap();
    let message = expect_control_message(
        &rx,
        Some(&mut child),
        &fx,
        &block_id,
        "navigate request reached the socket",
    );
    match message.request {
        ControlRequest::Navigate(nav) => assert_eq!(
            nav.target,
            NavigateTarget::Worktrees {
                path: None,
                action: Some(rex_explorer_cli::git_workspace::socket::WorktreeTargetAction::New),
            }
        ),
        other => panic!("expected navigate, got {other:?}"),
    }
    let _ = message.reply.send(Ok(()));
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    drop(server);
    let _ = std::fs::remove_file(socket::state_path_in(&fx.runtime, &block_id));
}

#[test]
fn open_branch_action_routes_the_pane_dialog_target() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if !git_available() {
        return;
    }
    let block_id = format!("block:git-open-branch-{}", unique_suffix());
    let fx = fixture(&block_id, None, None);
    struct RexEnv(&'static str, Option<std::ffi::OsString>);
    impl Drop for RexEnv {
        fn drop(&mut self) {
            // SAFETY: the test holds ENV_LOCK.
            unsafe {
                match &self.1 {
                    Some(value) => std::env::set_var(self.0, value),
                    None => std::env::remove_var(self.0),
                }
            }
        }
    }
    let _rex_env = RexEnv(
        "REX_EXPLORER_REX_BIN",
        std::env::var_os("REX_EXPLORER_REX_BIN"),
    );
    let _xdg_env = RexEnv("XDG_RUNTIME_DIR", std::env::var_os("XDG_RUNTIME_DIR"));
    // SAFETY: the test holds ENV_LOCK.
    unsafe {
        std::env::set_var("REX_EXPLORER_REX_BIN", &fx.rex);
        std::env::set_var("XDG_RUNTIME_DIR", &fx.xdg_runtime);
    }
    socket::write_owner_state_in(&fx.runtime, &block_id, "window:w1", &fx.repo).unwrap();
    let (tx, rx) = std::sync::mpsc::channel::<ControlMessage>();
    let server =
        socket::ControlServer::bind_at(socket::socket_path_in(&fx.runtime, &block_id), tx).unwrap();
    let action = BranchAction::Delete {
        branch: "feature".to_string(),
    };
    let expected = action.clone();
    let handle = std::thread::spawn({
        let repo = fx.repo.clone();
        move || {
            rex_explorer_cli::git_workspace::open::open_branch_action("session:test", &repo, action)
        }
    });
    let message = expect_control_message(
        &rx,
        None,
        &fx,
        &block_id,
        "branch navigate request reached the socket",
    );
    match message.request {
        ControlRequest::Navigate(nav) => {
            assert_eq!(nav.target, NavigateTarget::Branch { action: expected })
        }
        other => panic!("expected navigate, got {other:?}"),
    }
    let _ = message.reply.send(Ok(()));
    let out = handle.join().unwrap().unwrap();
    assert!(!out.created);
    assert_eq!(out.block_id, block_id);
    drop(server);
    let _ = std::fs::remove_file(socket::state_path_in(&fx.runtime, &block_id));
}

#[test]
fn open_stash_routes_the_pane_targets() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if !git_available() {
        return;
    }
    let block_id = format!("block:git-open-stash-{}", unique_suffix());
    let fx = fixture(&block_id, None, None);
    struct RexEnv(&'static str, Option<std::ffi::OsString>);
    impl Drop for RexEnv {
        fn drop(&mut self) {
            // SAFETY: the test holds ENV_LOCK.
            unsafe {
                match &self.1 {
                    Some(value) => std::env::set_var(self.0, value),
                    None => std::env::remove_var(self.0),
                }
            }
        }
    }
    let _rex_env = RexEnv(
        "REX_EXPLORER_REX_BIN",
        std::env::var_os("REX_EXPLORER_REX_BIN"),
    );
    let _xdg_env = RexEnv("XDG_RUNTIME_DIR", std::env::var_os("XDG_RUNTIME_DIR"));
    // SAFETY: the test holds ENV_LOCK.
    unsafe {
        std::env::set_var("REX_EXPLORER_REX_BIN", &fx.rex);
        std::env::set_var("XDG_RUNTIME_DIR", &fx.xdg_runtime);
    }
    socket::write_owner_state_in(&fx.runtime, &block_id, "window:w1", &fx.repo).unwrap();
    let (tx, rx) = std::sync::mpsc::channel::<ControlMessage>();
    let server =
        socket::ControlServer::bind_at(socket::socket_path_in(&fx.runtime, &block_id), tx).unwrap();
    let sha = "a".repeat(40);

    for action in [None, Some(StashAction::Drop)] {
        let expected = NavigateTarget::Stash {
            index: 1,
            sha: Oid::new(&sha).unwrap(),
            action,
        };
        let handle = std::thread::spawn({
            let repo = fx.repo.clone();
            let sha = sha.clone();
            move || match action {
                Some(action) => rex_explorer_cli::git_workspace::open::open_stash_action(
                    "session:test",
                    &repo,
                    1,
                    &sha,
                    action,
                ),
                None => rex_explorer_cli::git_workspace::open::open_stash(
                    "session:test",
                    &repo,
                    1,
                    &sha,
                ),
            }
        });
        let message = expect_control_message(
            &rx,
            None,
            &fx,
            &block_id,
            "stash navigate request reached the socket",
        );
        match message.request {
            ControlRequest::Navigate(nav) => assert_eq!(nav.target, expected),
            other => panic!("expected navigate, got {other:?}"),
        }
        let _ = message.reply.send(Ok(()));
        let out = handle.join().unwrap().unwrap();
        assert!(!out.created);
        assert_eq!(out.block_id, block_id);
    }
    drop(server);
    let _ = std::fs::remove_file(socket::state_path_in(&fx.runtime, &block_id));
}

#[test]
fn git_workspace_open_creates_a_new_layer_when_missing() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if !git_available() {
        return;
    }
    let block_id = format!("block:git-open-new-{}", unique_suffix());
    let view = json!({
        "active_window_id": "window:w1",
        "windows": [{
            "window_id": "window:w1",
            "layers": [{
                "layer_id": "layer:tiled",
                "kind": "tiled",
                "bounds": [0, 0, 1, 1],
                "blocks": [{"block_id": "block:term", "label": "shell"}]
            }]
        }]
    });
    let fx = fixture(&block_id, None, Some(view));
    let out = command(
        &fx,
        &[
            "git-workspace-open",
            "--session",
            "session:test",
            "--repo",
            fx.repo.to_str().unwrap(),
            "--format",
            "json",
        ],
    )
    .output()
    .unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let value: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        value,
        json!({"layer_id": "layer:new", "block_id": "block:new", "created": true})
    );
    let root = discover(&fx.repo).unwrap();
    let log = log_text(&fx);
    assert!(
        log.contains("-s\nsession:test\napi\ncall\nsession.new_layer\n"),
        "new_layer must pass -s session: {log}"
    );
    assert!(log.contains("com.superlogical.terminal.shell"), "{log}");
    assert!(log.contains("rex-explorer git"), "{log}");
    assert!(log.contains("git-workspace"), "{log}");
    assert!(log.contains("--session"), "{log}");
    assert!(log.contains("--repo"), "{log}");
    assert!(
        log.contains(&root.root.display().to_string()),
        "root path in command/cwd: {log}"
    );
    assert!(log.contains("\"shell\":\"none\""), "{log}");
    assert!(log.contains("\"bounds\":["), "{log}");
    assert!(
        !log.contains("REX_EXPLORER_DRAG_TRACE"),
        "trace env unset: {log}"
    );
    let _ = std::fs::remove_file(socket::state_path_in(&fx.runtime, "block:new"));
}

#[test]
fn git_workspace_open_forwards_drag_trace_env_to_new_layer() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if !git_available() {
        return;
    }
    let block_id = format!("block:git-open-trace-{}", unique_suffix());
    let view = json!({
        "active_window_id": "window:w1",
        "windows": [{
            "window_id": "window:w1",
            "layers": [{
                "layer_id": "layer:tiled",
                "kind": "tiled",
                "bounds": [0, 0, 1, 1],
                "blocks": [{"block_id": "block:term", "label": "shell"}]
            }]
        }]
    });
    let fx = fixture(&block_id, None, Some(view));
    let trace = "/tmp/rex-explorer-drag-trace-test.log";
    let out = command(
        &fx,
        &[
            "git-workspace-open",
            "--session",
            "session:test",
            "--repo",
            fx.repo.to_str().unwrap(),
            "--format",
            "json",
        ],
    )
    .env("REX_EXPLORER_DRAG_TRACE", trace)
    .output()
    .unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let log = log_text(&fx);
    assert!(
        log.contains(&format!(
            "\"env\":{{\"REX_EXPLORER_DRAG_TRACE\":\"{trace}\"}}"
        )),
        "trace env must reach new_layer options: {log}"
    );
    let _ = std::fs::remove_file(socket::state_path_in(&fx.runtime, "block:new"));
}

#[test]
fn git_workspace_open_never_reuses_a_user_block_with_the_same_label() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if !git_available() {
        return;
    }
    let block_id = format!("block:git-open-user-{}", unique_suffix());
    let view = json!({
        "active_window_id": "window:w1",
        "windows": [{
            "window_id": "window:w1",
            "layers": [{
                "layer_id": "layer:user",
                "kind": "floating",
                "bounds": [0.2, 0.2, 0.5, 0.5],
                "blocks": [{"block_id": block_id, "label": "rex-explorer git"}]
            }]
        }]
    });
    let fx = fixture(&block_id, None, Some(view));
    let out = command(
        &fx,
        &[
            "git-workspace-open",
            "--session",
            "session:test",
            "--repo",
            fx.repo.to_str().unwrap(),
            "--format",
            "json",
        ],
    )
    .output()
    .unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let value: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(value["created"], true, "must create a fresh layer: {value}");
    assert_ne!(value["block_id"], block_id.as_str());
    let _ = std::fs::remove_file(socket::state_path_in(&fx.runtime, "block:new"));
}

#[test]
fn git_workspace_open_validates_view_arguments() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if !git_available() {
        return;
    }
    let fx = fixture("block:git-open-bad-values", None, None);
    let cases: [(&[&str], &str); 3] = [
        (&["--view", "graph", "--sha", "abc"], "40-hex"),
        (
            &["--view", "changes", "--file", "../escape"],
            "path escapes",
        ),
        (
            &["--view", "changes", "--file", "a.txt", "--side", "sideways"],
            "invalid value",
        ),
    ];
    for (args, needle) in cases {
        let mut full = vec![
            "git-workspace-open",
            "--session",
            "session:test",
            "--repo",
            fx.repo.to_str().unwrap(),
            "--format",
            "json",
        ];
        full.extend_from_slice(args);
        let out = command(&fx, &full).output().unwrap();
        assert!(
            !out.status.success(),
            "{args:?} must be rejected, stdout: {}",
            String::from_utf8_lossy(&out.stdout)
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains(needle), "{args:?}: {stderr}");
        assert!(
            log_text(&fx).is_empty(),
            "{args:?} rejected before calling rex: {}",
            log_text(&fx)
        );
    }
}

#[test]
fn git_workspace_open_accepts_a_hyphen_prefixed_file() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if !git_available() {
        return;
    }
    let block_id = format!("block:git-open-dash-{}", unique_suffix());
    let view = json!({
        "active_window_id": "window:w1",
        "windows": [{
            "window_id": "window:w1",
            "layers": [{
                "layer_id": "layer:tiled",
                "kind": "tiled",
                "bounds": [0, 0, 1, 1],
                "blocks": [{"block_id": "block:term", "label": "shell"}]
            }]
        }]
    });
    let fx = fixture(&block_id, None, Some(view));
    let out = command(
        &fx,
        &[
            "git-workspace-open",
            "--session",
            "session:test",
            "--repo",
            fx.repo.to_str().unwrap(),
            "--view",
            "changes",
            "--file",
            "-x.md",
            "--format",
            "json",
        ],
    )
    .output()
    .unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let log = log_text(&fx);
    assert!(log.contains("\"-x.md\""), "file passed to new_layer: {log}");
    let _ = std::fs::remove_file(socket::state_path_in(&fx.runtime, "block:new"));
}
