use std::process::Command;

fn bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_rex-explorer"))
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
