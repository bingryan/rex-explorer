mod git_fixtures;

use std::path::Path;
use std::time::{Duration, Instant};

use git_fixtures::*;
use rex_explorer_core::git::exec::{CancelToken, GitCommand, sanitize_remote_urls};
use rex_explorer_core::git::repo::{Head, RepositoryContext, discover};
use rex_explorer_core::git::sync::{SyncOptions, fetch, fetch_with};
use rex_explorer_core::git::{GIT_BIN_ENV, GitError};

/// ETXTBSY-safe fake script: write a temp sibling, sync, chmod, rename.
fn write_script(path: &Path, body: &str) {
    let tmp = path.with_extension("tmp");
    let mut file = std::fs::File::create(&tmp).unwrap();
    std::io::Write::write_all(&mut file, body.as_bytes()).unwrap();
    file.sync_all().unwrap();
    drop(file);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    std::fs::rename(&tmp, path).unwrap();
}

fn bare_remote(path: &Path) {
    std::fs::create_dir_all(path).unwrap();
    git_ok(path, &["init", "-q", "--bare", "-b", "main"]);
}

fn record_ssh(dir: &Path, name: &str, log: &Path) -> std::path::PathBuf {
    let path = dir.join(name);
    write_script(
        &path,
        &format!(
            "#!/bin/sh\nfor arg in \"$@\"; do printf '%s\\n' \"$arg\" >> '{}'; done\nexit 1\n",
            log.display()
        ),
    );
    path
}

fn ssh_repo(tmp: &Path) -> RepositoryContext {
    let root = tmp.join("repo");
    init_empty_repo(&root);
    commit_file(&root, "a.txt", "a\n", "init", 1_704_067_200);
    git_ok(
        &root,
        &["remote", "add", "origin", "ssh://127.0.0.1:9/repo.git"],
    );
    discover(&root).unwrap()
}

fn isolate_git_config(tmp: &Path) -> (EnvGuard, EnvGuard) {
    let empty = tmp.join("empty.gitconfig");
    std::fs::write(&empty, "").unwrap();
    (
        EnvGuard::set("GIT_CONFIG_NOSYSTEM", "1"),
        EnvGuard::set("GIT_CONFIG_GLOBAL", empty.to_str().unwrap()),
    )
}

fn assert_batch_mode_logged(log: &Path) -> String {
    let logged = std::fs::read_to_string(log).unwrap_or_default();
    assert!(
        logged.lines().any(|line| line == "-o"),
        "ssh argv must include -o: {logged:?}"
    );
    assert!(
        logged.lines().any(|line| line == "BatchMode=yes"),
        "ssh argv must include BatchMode=yes: {logged:?}"
    );
    logged
}

#[test]
fn sanitize_remote_urls_strips_userinfo_everywhere() {
    let _lock = env_lock();
    assert_eq!(
        sanitize_remote_urls("fatal: unable to access 'https://user:hunter2@host/x.git/': denied"),
        "fatal: unable to access 'https://host/x.git/': denied"
    );
    assert_eq!(
        sanitize_remote_urls("ssh://git@host/repo.git"),
        "ssh://***@host/repo.git"
    );
    assert_eq!(
        sanitize_remote_urls("a http://u:p@h1/x and b https://u2@h2/y"),
        "a http://h1/x and b https://***@h2/y"
    );
    assert_eq!(
        sanitize_remote_urls("https://host.com,me@evil.com/x"),
        "https://***@evil.com/x"
    );
    assert_ne!(
        sanitize_remote_urls("https://host.com,me@evil.com/x"),
        "https://evil.com/x",
        "the visible host part before @ must not disappear"
    );
    assert_eq!(
        sanitize_remote_urls("plain /tmp/repo and git@github.com:org/repo.git"),
        "plain /tmp/repo and git@github.com:org/repo.git"
    );
    assert_eq!(
        sanitize_remote_urls("https://u:p/x@host"),
        "https://host",
        "credentials containing a slash must still be stripped"
    );
    assert_eq!(
        sanitize_remote_urls("https://u:p?x@host/repo.git"),
        "https://host/repo.git"
    );
    assert_eq!(
        sanitize_remote_urls("https://u:p#x@host/repo.git"),
        "https://host/repo.git"
    );
    assert_eq!(
        sanitize_remote_urls("https://host:8080/path?e=a@b.c"),
        "https://host:8080/path?e=a@b.c",
        "a port colon must not be mistaken for credentials"
    );
    assert_eq!(
        sanitize_remote_urls("https://host:443/@scope/pkg"),
        "https://host:443/@scope/pkg",
        "a port before an @-scoped path must be preserved"
    );
    assert_eq!(
        sanitize_remote_urls("'https://host:8080/r','a@b.c'"),
        "'https://host:8080/r','a@b.c'",
        "quoted and comma-separated tokens must not join credentials"
    );
}

#[test]
fn sanitize_remote_urls_strips_tricky_userinfo_in_quotes_and_parens() {
    let tricky = [
        "it's-secret",
        "p)secret",
        "p@ss",
        "user:pass",
        "p%40ss",
        "unicode-π-word",
        ")'@:%40π",
        "p/secret",
        "p#secret",
        "p?secret",
        "a/b#c?d",
    ];
    for candidate in tricky {
        let url = format!("https://user:{candidate}@host.example/x.git/");
        let bare_url = format!("https://user:{candidate}@host.example");
        let cases = [
            (
                format!("unable to access '{url}': denied"),
                "unable to access 'https://host.example/x.git/': denied".to_string(),
            ),
            (
                format!("fatal: unable to access '{url}'"),
                "fatal: unable to access 'https://host.example/x.git/'".to_string(),
            ),
            (
                format!("({url})"),
                "(https://host.example/x.git/)".to_string(),
            ),
            (
                format!("unable to access '{bare_url}': denied"),
                "unable to access 'https://host.example': denied".to_string(),
            ),
            (
                format!("({bare_url})"),
                "(https://host.example)".to_string(),
            ),
        ];
        for (input, expected) in cases {
            let sanitized = sanitize_remote_urls(&input);
            assert_eq!(sanitized, expected, "input: {input:?}");
            assert!(
                !sanitized.contains(candidate),
                "credential leaked from {input:?}: {sanitized:?}"
            );
        }
    }
}

#[test]
fn fetch_refuses_when_refspec_probe_fails() {
    let _lock = env_lock();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    commit_file(&root, "a.txt", "a\n", "init", 1_704_067_200);
    git_ok(
        &root,
        &["remote", "add", "origin", "https://example.invalid/x.git"],
    );
    let ctx = discover(&root).unwrap();
    let log = tmp.path().join("fake-git.log");
    let fake = tmp.path().join("fake-git");
    write_script(
        &fake,
        &format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\necho 'fatal: simulated config failure' >&2\nexit 2\n",
            log.display()
        ),
    );
    let _bin = EnvGuard::set(GIT_BIN_ENV, fake.to_str().unwrap());
    let err = fetch(&ctx, Some("origin")).expect_err("failed probe must fail closed");
    let message = err.to_string();
    assert!(
        message.contains("could not read remote.origin.fetch"),
        "{message}"
    );
    assert!(message.contains("use a terminal"), "{message}");
    let logged = std::fs::read_to_string(&log).unwrap_or_default();
    assert_eq!(
        logged.lines().count(),
        1,
        "fetch must stop after the failed probe: {logged:?}"
    );
    assert!(
        logged.contains("config --get-all remote.origin.fetch"),
        "probe must have been attempted: {logged:?}"
    );
}

#[test]
fn executor_sets_non_interactive_auth_environment() {
    let _lock = env_lock();
    let tmp = tempfile::tempdir().unwrap();
    let fake = tmp.path().join("fake-git");
    write_script(
        &fake,
        r#"#!/bin/sh
printf 'TERM=%s\n' "$GIT_TERMINAL_PROMPT"
printf 'GCM=%s\n' "$GCM_INTERACTIVE"
printf 'ASKPASS=%s\n' "$GIT_ASKPASS"
printf 'SSH_ASKPASS=%s\n' "${SSH_ASKPASS-unset}"
printf 'SSH_REQ=%s\n' "$SSH_ASKPASS_REQUIRE"
printf 'SSH_CMD=%s\n' "$GIT_SSH_COMMAND"
exit 0
"#,
    );
    let _bin = EnvGuard::set(GIT_BIN_ENV, fake.to_str().unwrap());
    let _askpass = EnvGuard::set("GIT_ASKPASS", "/bin/echo");
    let _ssh_askpass = EnvGuard::set("SSH_ASKPASS", "/bin/echo");
    let _ssh = EnvGuard::set("GIT_SSH_COMMAND", "/opt/custom-ssh -i /tmp/key");
    let out = GitCommand::read(tmp.path(), ["fetch", "origin"])
        .network(true)
        .run()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("TERM=0\n"), "{text}");
    assert!(text.contains("GCM=never\n"), "{text}");
    let askpass = text
        .lines()
        .find_map(|line| line.strip_prefix("ASKPASS="))
        .unwrap();
    assert!(
        askpass.ends_with("/false") || askpass == "false",
        "GIT_ASKPASS must be a failing helper: {askpass:?}"
    );
    assert!(text.contains("SSH_ASKPASS=unset\n"), "{text}");
    assert!(text.contains("SSH_REQ=never\n"), "{text}");
    assert!(
        text.contains("SSH_CMD=/opt/custom-ssh -i /tmp/key -o BatchMode=yes\n"),
        "user GIT_SSH_COMMAND must be kept and appended to: {text}"
    );

    {
        let _empty_ssh = EnvGuard::set("GIT_SSH_COMMAND", "");
        let out = GitCommand::read(tmp.path(), ["fetch", "origin"])
            .network(true)
            .run()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(
            text.contains("SSH_CMD=ssh -o BatchMode=yes\n"),
            "default ssh command must enable BatchMode: {text}"
        );
    }
}

#[test]
fn unreachable_remote_fails_fast() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    commit_file(&root, "a.txt", "a\n", "init", 1_704_067_200);
    git_ok(
        &root,
        &["remote", "add", "origin", "http://127.0.0.1:9/x.git"],
    );
    let ctx = discover(&root).unwrap();
    let started = Instant::now();
    let err = fetch_with(
        &ctx,
        Some("origin"),
        &SyncOptions::with_timeout(Duration::from_secs(5)),
    )
    .expect_err("unreachable remote must fail");
    assert!(
        !matches!(err, GitError::Timeout { .. }),
        "must fail fast, not time out: {err:?}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "unreachable remote took {:?}",
        started.elapsed()
    );
    assert!(!err.to_string().is_empty());
}

#[test]
fn auth_failure_is_clear_and_credentials_never_surface() {
    let _lock = env_lock();
    let tmp = tempfile::tempdir().unwrap();
    let ctx = RepositoryContext {
        root: tmp.path().to_path_buf(),
        git_dir: tmp.path().join(".git"),
        head: Head::Branch("main".into()),
        upstream: None,
    };

    let fake = tmp.path().join("fake-auth");
    write_script(
        &fake,
        r#"#!/bin/sh
case " $* " in
  *" config "*) exit 1 ;;
esac
printf "fatal: Authentication failed for 'https://user:hunter2@host/x.git/'\n" >&2
exit 128
"#,
    );
    {
        let _bin = EnvGuard::set(GIT_BIN_ENV, fake.to_str().unwrap());
        let err = fetch(&ctx, Some("origin")).expect_err("auth fails");
        assert!(
            matches!(err, GitError::AuthenticationRequired),
            "expected AuthenticationRequired, got {err:?}"
        );
        let message = err.to_string();
        assert!(
            message.contains("authentication required"),
            "missing clear auth message: {message}"
        );
        assert!(
            message.contains("git fetch"),
            "must point at terminal fetch: {message}"
        );
        assert!(!message.contains("hunter2"), "{message}");
        assert!(!message.contains("user:"), "{message}");
        assert!(!message.contains("https://"), "{message}");
    }

    let fake_failed = tmp.path().join("fake-failed");
    write_script(
        &fake_failed,
        r#"#!/bin/sh
case " $* " in
  *" config "*) exit 1 ;;
esac
printf "fatal: unable to access 'https://user:hunter2@host/x.git/': Could not resolve host: host\n" >&2
exit 128
"#,
    );
    {
        let _bin = EnvGuard::set(GIT_BIN_ENV, fake_failed.to_str().unwrap());
        let err = fetch(&ctx, Some("origin")).expect_err("network failure");
        assert!(
            matches!(err, GitError::Failed { .. }),
            "expected Failed, got {err:?}"
        );
        let message = err.to_string();
        assert!(!message.contains("hunter2"), "{message}");
        assert!(!message.contains("user:"), "{message}");
        assert!(
            message.contains("https://host/x.git/"),
            "sanitized URL should remain: {message}"
        );
    }

    let fake_sleep = tmp.path().join("fake-sleep");
    write_script(&fake_sleep, "#!/bin/sh\nsleep 5\n");
    {
        let _bin = EnvGuard::set(GIT_BIN_ENV, fake_sleep.to_str().unwrap());
        let err = GitCommand::read(tmp.path(), ["fetch", "https://user:hunter2@host/x.git"])
            .timeout(Duration::from_millis(200))
            .run()
            .expect_err("times out");
        assert!(matches!(err, GitError::Timeout { .. }), "{err:?}");
        let message = err.to_string();
        assert!(!message.contains("hunter2"), "{message}");
        assert!(message.contains("https://host/x.git"), "{message}");
    }
}

#[test]
fn cancel_kills_the_process_group() {
    let _lock = env_lock();
    let tmp = tempfile::tempdir().unwrap();
    let pid_file = tmp.path().join("cancel-child.pid");
    let fake = tmp.path().join("fake-cancel");
    write_script(
        &fake,
        &format!(
            "#!/bin/sh\ncase \" $* \" in *\" config \"*) exit 1 ;; esac\nsleep 30 &\necho $! > '{}'\nwait\n",
            pid_file.display()
        ),
    );
    let _bin = EnvGuard::set(GIT_BIN_ENV, fake.to_str().unwrap());
    let ctx = RepositoryContext {
        root: tmp.path().to_path_buf(),
        git_dir: tmp.path().join(".git"),
        head: Head::Branch("main".into()),
        upstream: None,
    };
    let token = CancelToken::new();
    let cancel = token.clone();
    let handle = std::thread::spawn(move || {
        fetch_with(
            &ctx,
            Some("origin"),
            &SyncOptions::with_timeout(Duration::from_secs(30)).with_cancel(cancel),
        )
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    while !pid_file.is_file() {
        assert!(Instant::now() < deadline, "fake git never started");
        std::thread::sleep(Duration::from_millis(10));
    }
    token.cancel();
    let err = handle.join().unwrap().expect_err("cancelled fetch");
    assert!(
        matches!(err, GitError::Cancelled { .. }),
        "expected Cancelled, got {err:?}"
    );
    let pid = std::fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .to_string();
    let mut dead = false;
    for _ in 0..200 {
        let status = std::process::Command::new("kill")
            .args(["-0", &pid])
            .status()
            .expect("kill spawns");
        if !status.success() {
            dead = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        dead,
        "cancelled child {pid} survived the process-group kill"
    );
}

#[test]
fn ssh_command_env_override_keeps_user_args_and_adds_batch_mode() {
    let _lock = env_lock();
    let tmp = tempfile::tempdir().unwrap();
    let (_nosystem, _global) = isolate_git_config(tmp.path());
    let log = tmp.path().join("ssh.log");
    let fake = record_ssh(tmp.path(), "fake-ssh", &log);
    let _cmd = EnvGuard::set(
        "GIT_SSH_COMMAND",
        &format!("{} -i /tmp/key", fake.display()),
    );
    let _git_ssh = EnvGuard::set("GIT_SSH", "");
    let ctx = ssh_repo(tmp.path());
    let _ = fetch(&ctx, Some("origin"));
    let logged = assert_batch_mode_logged(&log);
    assert!(logged.contains("/tmp/key"), "user args kept: {logged:?}");
}

#[test]
fn ssh_command_config_value_is_respected() {
    let _lock = env_lock();
    let tmp = tempfile::tempdir().unwrap();
    let (_nosystem, _global) = isolate_git_config(tmp.path());
    let _cmd = EnvGuard::set("GIT_SSH_COMMAND", "");
    let _git_ssh = EnvGuard::set("GIT_SSH", "");
    let log = tmp.path().join("ssh.log");
    let fake = record_ssh(tmp.path(), "fake-ssh", &log);
    let ctx = ssh_repo(tmp.path());
    git_ok(
        &ctx.root,
        &[
            "config",
            "core.sshCommand",
            &format!("{} -i /tmp/key", fake.display()),
        ],
    );
    let _ = fetch(&ctx, Some("origin"));
    let logged = assert_batch_mode_logged(&log);
    assert!(logged.contains("/tmp/key"), "config args kept: {logged:?}");
}

#[test]
fn ssh_config_probe_timeout_is_not_cached_and_falls_back_to_plain_ssh() {
    let _lock = env_lock();
    let tmp = tempfile::tempdir().unwrap();
    let (_nosystem, _global) = isolate_git_config(tmp.path());
    let _cmd = EnvGuard::set("GIT_SSH_COMMAND", "");
    let _git_ssh = EnvGuard::set("GIT_SSH", "");
    let marker = tmp.path().join("probed");
    let log = tmp.path().join("git.log");
    let fake = tmp.path().join("slow-once-git");
    write_script(
        &fake,
        &format!(
            r#"#!/bin/sh
case " $* " in
  *" config --get core.sshCommand "*)
    if [ -f '{marker}' ]; then
      printf 'configured-ssh -i /tmp/key\n'
      exit 0
    fi
    touch '{marker}'
    exec sleep 10
    ;;
  *)
    printf '%s\n' "${{GIT_SSH_COMMAND-unset}}" >> '{log}'
    exit 0
    ;;
esac
"#,
            marker = marker.display(),
            log = log.display(),
        ),
    );
    let ctx = ssh_repo(tmp.path());
    let _bin = EnvGuard::set(GIT_BIN_ENV, fake.to_str().unwrap());

    GitCommand::read(&ctx.root, ["fetch", "origin"])
        .network(true)
        .run()
        .unwrap();
    GitCommand::read(&ctx.root, ["fetch", "origin"])
        .network(true)
        .run()
        .unwrap();

    let logged = std::fs::read_to_string(&log).unwrap();
    let lines: Vec<&str> = logged.lines().collect();
    assert_eq!(
        lines.first().copied(),
        Some("ssh -o BatchMode=yes"),
        "a timed-out probe must fall back to plain ssh for that command: {lines:?}"
    );
    assert_eq!(
        lines.get(1).copied(),
        Some("configured-ssh -i /tmp/key -o BatchMode=yes"),
        "the timeout must not be cached; the next command re-probes: {lines:?}"
    );
}

#[test]
fn ssh_command_plain_git_ssh_is_wrapped_with_batch_mode() {
    let _lock = env_lock();
    let tmp = tempfile::tempdir().unwrap();
    let (_nosystem, _global) = isolate_git_config(tmp.path());
    let bin = tmp.path().join("sshbin");
    std::fs::create_dir_all(&bin).unwrap();
    let log = tmp.path().join("ssh.log");
    let fake = record_ssh(&bin, "ssh", &log);
    let _cmd = EnvGuard::set("GIT_SSH_COMMAND", "");
    let _git_ssh = EnvGuard::set("GIT_SSH", fake.to_str().unwrap());
    let ctx = ssh_repo(tmp.path());
    let _ = fetch(&ctx, Some("origin"));
    assert_batch_mode_logged(&log);
}

#[test]
fn ssh_command_non_plain_git_ssh_is_left_alone() {
    let _lock = env_lock();
    let tmp = tempfile::tempdir().unwrap();
    let (_nosystem, _global) = isolate_git_config(tmp.path());
    let log = tmp.path().join("ssh.log");
    let fake = record_ssh(tmp.path(), "fake-ssh-wrapper", &log);
    let _cmd = EnvGuard::set("GIT_SSH_COMMAND", "");
    let _git_ssh = EnvGuard::set("GIT_SSH", fake.to_str().unwrap());
    let ctx = ssh_repo(tmp.path());
    let _ = fetch(&ctx, Some("origin"));
    let logged = std::fs::read_to_string(&log).unwrap_or_default();
    assert!(logged.contains("127.0.0.1"), "GIT_SSH used: {logged:?}");
    assert!(
        !logged.contains("BatchMode=yes"),
        "non-plain GIT_SSH must be left alone: {logged:?}"
    );
}

#[test]
fn ssh_command_default_uses_ssh_with_batch_mode() {
    let _lock = env_lock();
    let tmp = tempfile::tempdir().unwrap();
    let (_nosystem, _global) = isolate_git_config(tmp.path());
    let bin = tmp.path().join("sshbin");
    std::fs::create_dir_all(&bin).unwrap();
    let log = tmp.path().join("ssh.log");
    record_ssh(&bin, "ssh", &log);
    let old_path = std::env::var("PATH").unwrap_or_default();
    let _path = EnvGuard::set("PATH", &format!("{}:{old_path}", bin.display()));
    let _cmd = EnvGuard::set("GIT_SSH_COMMAND", "");
    let _git_ssh = EnvGuard::set("GIT_SSH", "");
    let ctx = ssh_repo(tmp.path());
    let _ = fetch(&ctx, Some("origin"));
    assert_batch_mode_logged(&log);
}

#[test]
fn fake_ssh_timeout_kills_the_process_group() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let bare = tmp.path().join("origin.git");
    bare_remote(&bare);
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    commit_file(&root, "a.txt", "a\n", "init", 1_704_067_200);
    git_ok(
        &root,
        &["remote", "add", "origin", "ssh://example.invalid/repo.git"],
    );
    let pid_file = tmp.path().join("ssh-child.pid");
    let fake_ssh = tmp.path().join("fake-ssh");
    write_script(
        &fake_ssh,
        &format!(
            "#!/bin/sh\nsleep 30 &\necho $! > '{}'\nwait\n",
            pid_file.display()
        ),
    );
    let _ssh = EnvGuard::set("GIT_SSH_COMMAND", fake_ssh.to_str().unwrap());
    let ctx = discover(&root).unwrap();
    let err = fetch_with(
        &ctx,
        Some("origin"),
        &SyncOptions::with_timeout(Duration::from_secs(3)),
    )
    .expect_err("fake ssh must time out");
    assert!(
        matches!(err, GitError::Timeout { .. }),
        "expected Timeout, got {err:?}"
    );
    let pid = std::fs::read_to_string(&pid_file)
        .expect("ssh child pid recorded")
        .trim()
        .to_string();
    assert!(!pid.is_empty());
    let mut dead = false;
    for _ in 0..200 {
        let status = std::process::Command::new("kill")
            .args(["-0", &pid])
            .status()
            .expect("kill spawns");
        if !status.success() {
            dead = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(dead, "ssh child {pid} survived the process-group kill");
}

#[test]
fn ssh_batch_mode_precedes_user_options_for_plain_ssh() {
    let _lock = env_lock();
    let tmp = tempfile::tempdir().unwrap();
    let (_nosystem, _global) = isolate_git_config(tmp.path());
    let bin = tmp.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let log = tmp.path().join("ssh.log");
    let fake = record_ssh(&bin, "ssh", &log);
    let _cmd = EnvGuard::set(
        "GIT_SSH_COMMAND",
        &format!("{} -i /tmp/key", fake.display()),
    );
    let _git_ssh = EnvGuard::set("GIT_SSH", "");
    let ctx = ssh_repo(tmp.path());
    let _ = fetch(&ctx, Some("origin"));
    let logged = std::fs::read_to_string(&log).unwrap();
    let lines: Vec<&str> = logged.lines().collect();
    let position = |needle: &str| {
        lines
            .iter()
            .position(|line| *line == needle)
            .unwrap_or(usize::MAX)
    };
    assert!(
        position("-o") < position("-i"),
        "BatchMode option must precede user options: {lines:?}"
    );
    assert!(
        position("BatchMode=yes") < position("-i"),
        "BatchMode=yes must be the first -o value: {lines:?}"
    );
    assert!(logged.contains("/tmp/key"), "user args kept: {logged:?}");
}
