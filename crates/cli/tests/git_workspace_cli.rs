use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::AsRawFd;
use std::os::fd::FromRawFd;
use std::os::unix::fs::PermissionsExt;

/// Write an executable script atomically (temp, sync, chmod, rename). Rename
/// keeps the inode, so a sibling test process forked mid-write that inherited
/// the open write fd can still hit ETXTBSY on Linux; the production spawn
/// retry covers that.
fn write_script(path: &std::path::Path, body: &str) {
    let tmp = path.with_extension("tmp");
    let mut file = std::fs::File::create(&tmp).unwrap();
    std::io::Write::write_all(&mut file, body.as_bytes()).unwrap();
    file.sync_all().unwrap();
    drop(file);
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::rename(&tmp, path).unwrap();
}
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_rex-explorer"))
}

fn open_test_pty(rows: u16, cols: u16) -> (std::fs::File, std::fs::File) {
    let mut master_fd = 0;
    let mut slave_fd = 0;
    let mut winsize = libc::winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    let rc = unsafe {
        libc::openpty(
            &mut master_fd,
            &mut slave_fd,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::addr_of_mut!(winsize),
        )
    };
    assert_eq!(rc, 0, "openpty failed");
    unsafe {
        (
            std::fs::File::from_raw_fd(master_fd),
            std::fs::File::from_raw_fd(slave_fd),
        )
    }
}

#[test]
fn git_workspace_refuses_without_a_tty() {
    let tmp = tempfile::tempdir().unwrap();
    let out = bin()
        .args([
            "git-workspace",
            "--session",
            "session:test",
            "--repo",
            tmp.path().to_str().unwrap(),
        ])
        .output()
        .expect("binary spawns");
    assert!(!out.status.success(), "must refuse without a tty");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("requires a tty"),
        "stderr should explain the tty requirement: {stderr:?}"
    );
}

#[test]
fn git_workspace_is_hidden_from_help() {
    let out = bin().arg("--help").output().expect("binary spawns");
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        !stdout
            .lines()
            .any(|line| line.trim_start().starts_with("git-workspace ")),
        "internal pane command should stay hidden: {stdout}"
    );
}

fn git(repo: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(repo)
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "-c",
            "init.defaultBranch=main",
            "-c",
            "advice.nestedTag=false",
        ])
        .args(args)
        .output()
        .expect("git runs");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn resolve_git() -> String {
    let out = Command::new("sh")
        .args(["-c", "command -v git"])
        .output()
        .expect("sh runs");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn commit_view_fetches(
    repo: &Path,
    sha: &str,
    git_log: &Path,
    wrapper: &Path,
    home: &Path,
) -> (String, usize) {
    let (mut master, slave) = open_test_pty(24, 100);
    let stdin = slave.try_clone().expect("dup stdin");
    let stdout = slave.try_clone().expect("dup stdout");
    let stderr = slave.try_clone().expect("dup stderr");
    drop(slave);
    let mut child = bin()
        .args([
            "git-workspace",
            "--session",
            "session:test",
            "--repo",
            repo.to_str().unwrap(),
            "--view",
            "commit",
            "--sha",
            sha,
        ])
        .env("REX_EXPLORER_GIT_BIN", wrapper)
        .env("HOME", home)
        .env_remove("REX_BLOCK")
        .stdin(Stdio::from(stdin))
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(stderr))
        .spawn()
        .expect("git-workspace spawns");
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut collected = Vec::new();
    let mut saw_subject: Option<Instant> = None;
    let mut buf = [0u8; 4096];
    while Instant::now() < deadline {
        let mut pfd = libc::pollfd {
            fd: master.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let ready = unsafe { libc::poll(&mut pfd, 1, 50) };
        if ready > 0 {
            match master.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    collected.extend_from_slice(&buf[..n]);
                    if saw_subject.is_none()
                        && String::from_utf8_lossy(&collected).contains("root commit")
                    {
                        saw_subject = Some(Instant::now());
                    }
                }
                Err(_) => {}
            }
        }
        if let Some(at) = saw_subject
            && at.elapsed() >= Duration::from_millis(800)
        {
            break;
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    let text = String::from_utf8_lossy(&collected).into_owned();
    let log = std::fs::read_to_string(git_log).unwrap_or_default();
    let fetches = log
        .lines()
        .filter(|line| line.contains("^{commit}"))
        .count();
    (text, fetches)
}

#[test]
fn commit_view_peels_annotated_and_nested_tags_with_one_fetch() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir(&home).unwrap();
    git(&repo, &["init", "-q"]);
    std::fs::write(repo.join("a.txt"), "hello\n").unwrap();
    git(&repo, &["add", "a.txt"]);
    git(&repo, &["commit", "-q", "-m", "root commit"]);
    git(&repo, &["tag", "-a", "v1", "-m", "release"]);
    git(&repo, &["tag", "-a", "v2", "-m", "nested", "v1"]);
    let tag = git(&repo, &["rev-parse", "v1"]).trim().to_string();
    let nested = git(&repo, &["rev-parse", "v2"]).trim().to_string();

    let real_git = resolve_git();
    assert!(!real_git.is_empty(), "git must be on PATH");

    for (label, sha) in [("annotated tag", tag), ("tag of tag", nested)] {
        let log = tmp.path().join(format!("{}.log", label.replace(' ', "_")));
        std::fs::write(&log, "").unwrap();
        let wrapper_with_log = tmp
            .path()
            .join(format!("git-wrapper-{}", label.replace(' ', "_")));
        write_script(
            &wrapper_with_log,
            &format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"{}\"\nexec '{real_git}' \"$@\"\n",
                log.display()
            ),
        );
        let (text, fetches) = commit_view_fetches(&repo, &sha, &log, &wrapper_with_log, &home);
        assert!(
            text.contains("root commit"),
            "{label}: commit view must show the peeled commit: {text:?}"
        );
        assert_eq!(
            fetches,
            1,
            "{label}: detail must be fetched once and the view stay stable; log: {:?}",
            std::fs::read_to_string(&log).unwrap_or_default()
        );
    }
}

fn runtime_dir(tmp: &Path) -> PathBuf {
    let uid = unsafe { libc::geteuid() };
    tmp.join(format!("rex-explorer-{uid}"))
}

fn read_block_state(dir: &Path, block: &str) -> Option<serde_json::Value> {
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !name.starts_with("s-") || !name.ends_with(".json") {
            continue;
        }
        let Ok(raw) = std::fs::read_to_string(entry.path()) else {
            continue;
        };
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&raw) else {
            continue;
        };
        if value.get("block_id").and_then(|v| v.as_str()) == Some(block) {
            return Some(value);
        }
    }
    None
}

fn socket_in(dir: &Path) -> Option<PathBuf> {
    std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .find(|path| {
            path.extension().and_then(|ext| ext.to_str()) == Some("sock")
                && path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("g-"))
        })
}

fn wait_until(timeout: Duration, mut check: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if check() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    check()
}

fn send_control(stream: &mut UnixStream, request: &serde_json::Value) -> serde_json::Value {
    writeln!(stream, "{request}").unwrap();
    stream.flush().unwrap();
    let mut line = String::new();
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    reader.read_line(&mut line).unwrap();
    serde_json::from_str(&line).expect("control reply JSON")
}

#[test]
fn tab3_file_diff_navigation_waits_for_a_fresh_status() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir(&home).unwrap();
    git(&repo, &["init", "-q"]);
    std::fs::write(repo.join("f1"), "one\n").unwrap();
    git(&repo, &["add", "f1"]);
    git(&repo, &["commit", "-q", "-m", "init"]);

    let block = format!("block:tab3-diff-{}", std::process::id());
    let view_path = tmp.path().join("view.json");
    let view = serde_json::json!({
        "active_window_id": "window:w1",
        "windows": [{
            "window_id": "window:w1",
            "layers": [{
                "layer_id": "layer:git",
                "kind": "floating",
                "bounds": [0.16, 0.06, 0.68, 0.84],
                "blocks": [{"block_id": block, "label": "rex-explorer git"}]
            }]
        }]
    });
    std::fs::write(&view_path, view.to_string()).unwrap();
    let fake_rex = tmp.path().join("fake-rex");
    write_script(
        &fake_rex,
        &format!(
            "#!/bin/sh\ncase \" $* \" in\n  *\" session.view \"*) cat '{}' ;;\n  *\" block.method \"*) printf '{{\"columns\":100,\"rows\":30}}\\n' ;;\n  *\" events \"*) sleep 30 ;;\n  *) printf '{{}}\\n' ;;\nesac\n",
            view_path.display()
        ),
    );

    let (mut master, slave) = open_test_pty(30, 100);
    let stdin = slave.try_clone().unwrap();
    let stdout = slave.try_clone().unwrap();
    let stderr = slave.try_clone().unwrap();
    drop(slave);
    let mut child = bin()
        .args([
            "git-workspace",
            "--session",
            "session:test",
            "--repo",
            repo.to_str().unwrap(),
        ])
        .env("REX_BLOCK", &block)
        .env("REX_EXPLORER_REX_BIN", &fake_rex)
        .env("HOME", &home)
        .env("TMPDIR", tmp.path())
        .env_remove("XDG_RUNTIME_DIR")
        .stdin(Stdio::from(stdin))
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(stderr))
        .spawn()
        .expect("git-workspace spawns");
    let output = std::sync::Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
    let reader_output = std::sync::Arc::clone(&output);
    std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        loop {
            match master.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => reader_output.lock().unwrap().extend_from_slice(&buf[..n]),
            }
        }
    });

    let dir = runtime_dir(tmp.path());
    assert!(
        wait_until(Duration::from_secs(30), || {
            read_block_state(&dir, &block).is_some_and(|state| state["view"] == "changes")
                && socket_in(&dir).is_some()
        }),
        "pane did not publish state and socket: state={:?} pty={:?}",
        read_block_state(&dir, &block),
        String::from_utf8_lossy(&output.lock().unwrap())
    );
    let socket = socket_in(&dir).unwrap();
    let mut stream = UnixStream::connect(&socket).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();

    // Work-tree edit after the pane cached its status.
    std::fs::write(repo.join("f1"), "one\ntwo\n").unwrap();
    let repo_root = git(&repo, &["rev-parse", "--show-toplevel"])
        .trim()
        .to_string();
    let reply = send_control(
        &mut stream,
        &serde_json::json!({
            "v": 1,
            "op": "navigate",
            "repo_root": repo_root,
            "target": {"kind": "file_diff", "file": "f1", "side": "unstaged"}
        }),
    );
    assert_eq!(reply["ok"], true, "navigate reply: {reply}");
    assert!(
        wait_until(Duration::from_secs(30), || {
            read_block_state(&dir, &block)
                .is_some_and(|state| state["view"] == "file_diff" && state["selected_file"] == "f1")
        }),
        "file diff did not open after the fresh status load: state={:?} pty={:?}",
        read_block_state(&dir, &block),
        String::from_utf8_lossy(&output.lock().unwrap())
    );

    let reply = send_control(
        &mut stream,
        &serde_json::json!({
            "v": 1,
            "op": "navigate",
            "repo_root": repo_root,
            "target": {"kind": "file_diff", "file": "missing.txt", "side": "unstaged"}
        }),
    );
    assert_eq!(reply["ok"], true, "navigate reply: {reply}");
    assert!(
        wait_until(Duration::from_secs(30), || {
            String::from_utf8_lossy(&output.lock().unwrap()).contains("missing.txt has no changes")
        }),
        "missing file notice not rendered: state={:?} pty={:?}",
        read_block_state(&dir, &block),
        String::from_utf8_lossy(&output.lock().unwrap())
    );
    assert!(
        read_block_state(&dir, &block).is_some_and(|state| {
            state["view"] == "changes" && state["selected_file"] == "missing.txt"
        }),
        "missing file stays on Changes: {:?}",
        read_block_state(&dir, &block)
    );

    let _ = child.kill();
    let _ = child.wait();
    let _ = std::fs::remove_file(&socket);
    for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("s-"))
        {
            let _ = std::fs::remove_file(path);
        }
    }
}

#[test]
fn tab3_pane_keeps_the_owner_window_id_when_its_layer_is_missing() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir(&home).unwrap();
    git(&repo, &["init", "-q"]);
    std::fs::write(repo.join("f1"), "one\n").unwrap();
    git(&repo, &["add", "f1"]);
    git(&repo, &["commit", "-q", "-m", "init"]);

    let block = format!("block:tab3-owner-{}", std::process::id());
    let view_path = tmp.path().join("view.json");
    let view = serde_json::json!({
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
    std::fs::write(&view_path, view.to_string()).unwrap();
    let fake_rex = tmp.path().join("fake-rex");
    write_script(
        &fake_rex,
        &format!(
            "#!/bin/sh\ncase \" $* \" in\n  *\" session.view \"*) cat '{}' ;;\n  *\" block.method \"*) printf '{{\"columns\":100,\"rows\":30}}\\n' ;;\n  *\" events \"*) sleep 30 ;;\n  *) printf '{{}}\\n' ;;\nesac\n",
            view_path.display()
        ),
    );

    let dir = runtime_dir(tmp.path());
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    let state_path = rex_explorer_cli::git_workspace::socket::state_path_in(&dir, &block);
    let owner = serde_json::json!({"block_id": block, "window_id": "window:w1"});
    std::fs::write(&state_path, owner.to_string()).unwrap();
    std::fs::set_permissions(&state_path, std::fs::Permissions::from_mode(0o600)).unwrap();

    let (mut master, slave) = open_test_pty(30, 100);
    let stdin = slave.try_clone().unwrap();
    let stdout = slave.try_clone().unwrap();
    let stderr = slave.try_clone().unwrap();
    drop(slave);
    let mut child = bin()
        .args([
            "git-workspace",
            "--session",
            "session:test",
            "--repo",
            repo.to_str().unwrap(),
        ])
        .env("REX_BLOCK", &block)
        .env("REX_EXPLORER_REX_BIN", &fake_rex)
        .env("HOME", &home)
        .env("TMPDIR", tmp.path())
        .env_remove("XDG_RUNTIME_DIR")
        .stdin(Stdio::from(stdin))
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(stderr))
        .spawn()
        .expect("git-workspace spawns");
    let output = std::sync::Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
    let reader_output = std::sync::Arc::clone(&output);
    std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        loop {
            match master.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => reader_output.lock().unwrap().extend_from_slice(&buf[..n]),
            }
        }
    });

    let expected_root = repo.canonicalize().unwrap().display().to_string();
    assert!(
        wait_until(Duration::from_secs(30), || {
            read_block_state(&dir, &block).is_some_and(|state| state["repo_root"] == expected_root)
        }),
        "pane did not publish its state: state={:?} pty={:?}",
        read_block_state(&dir, &block),
        String::from_utf8_lossy(&output.lock().unwrap())
    );
    let state = read_block_state(&dir, &block).unwrap();
    assert_eq!(
        state["window_id"], "window:w1",
        "first sync_state must keep the opener window_id: {state}"
    );

    let _ = child.kill();
    let _ = child.wait();
    let _ = std::fs::remove_file(&state_path);
    if let Some(socket) = socket_in(&dir) {
        let _ = std::fs::remove_file(socket);
    }
}

#[test]
fn git_workspace_accepts_a_hyphen_prefixed_file_argument() {
    let tmp = tempfile::tempdir().unwrap();
    let out = bin()
        .args([
            "git-workspace",
            "--session",
            "session:test",
            "--repo",
            tmp.path().to_str().unwrap(),
            "--file",
            "-x.md",
        ])
        .output()
        .expect("binary spawns");
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("requires a tty"),
        "-x.md must parse as the --file value, not a flag: {stderr:?}"
    );
}
