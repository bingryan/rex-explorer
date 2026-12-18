use std::process::Command;

fn run(home: &std::path::Path, args: &[&str]) -> (bool, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_rex-explorer"))
        .env("HOME", home)
        .args(args)
        .output()
        .expect("binary must spawn");
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    (out.status.success(), format!("{stdout}{stderr}"))
}

#[test]
fn repo_add_list_and_remove_flow() {
    let home = tempfile::tempdir().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let project = scratch.path().join("proj");
    let repo = scratch.path().join("repo");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::create_dir_all(&repo).unwrap();

    let (ok, out) = run(home.path(), &["add", project.to_str().unwrap()]);
    assert!(ok, "add project failed: {out}");

    let (ok, out) = run(
        home.path(),
        &[
            "repo",
            "add",
            "proj",
            repo.to_str().unwrap(),
            "--remote-url",
            "https://example.com/r.git",
            "--default-branch",
            "main",
        ],
    );
    assert!(ok, "repo add failed: {out}");
    let id = out
        .split_whitespace()
        .nth(2)
        .expect("repository id in output");

    let (ok, json) = run(home.path(), &["repo", "list", "proj", "--format", "json"]);
    assert!(ok, "repo list failed: {json}");
    assert!(json.contains("https://example.com/r.git"), "{json}");
    assert!(json.contains("\"default_branch\": \"main\""), "{json}");
    assert!(
        json.contains(&repo.file_name().unwrap().to_string_lossy().to_string()),
        "{json}"
    );

    let (ok, out) = run(home.path(), &["repo", "remove", "proj", id]);
    assert!(ok, "repo remove failed: {out}");
    let (ok, json) = run(home.path(), &["repo", "list", "proj", "--format", "json"]);
    assert!(ok, "{json}");
    assert_eq!(json.trim(), "[]");
}

#[test]
fn repo_add_rejects_missing_project_and_missing_path() {
    let home = tempfile::tempdir().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let project = scratch.path().join("proj");
    std::fs::create_dir_all(&project).unwrap();
    run(home.path(), &["add", project.to_str().unwrap()]);
    let (ok, out) = run(
        home.path(),
        &["repo", "add", "proj", "/definitely/missing/path"],
    );
    assert!(!ok, "missing repo path must fail: {out}");
    let (ok, out) = run(
        home.path(),
        &["repo", "add", "ghost", project.to_str().unwrap()],
    );
    assert!(!ok, "missing project must fail: {out}");
}

#[test]
fn repo_readd_same_path_prints_existing_id_and_removal_works() {
    let home = tempfile::tempdir().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let project = scratch.path().join("proj");
    let other = scratch.path().join("other");
    let repo = scratch.path().join("repo");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::create_dir_all(&other).unwrap();
    std::fs::create_dir_all(&repo).unwrap();
    run(home.path(), &["add", project.to_str().unwrap()]);
    run(
        home.path(),
        &["add", other.to_str().unwrap(), "--name", "other"],
    );

    let (ok, first) = run(
        home.path(),
        &[
            "repo",
            "add",
            "proj",
            repo.to_str().unwrap(),
            "--remote-url",
            "https://example.com/r.git",
        ],
    );
    assert!(ok, "first add failed: {first}");
    let first_id = first.split_whitespace().nth(2).unwrap().to_string();

    // Re-adding the same path (even under another project, without metadata)
    // must print the stored id and keep the original metadata.
    let (ok, second) = run(
        home.path(),
        &["repo", "add", "other", repo.to_str().unwrap()],
    );
    assert!(ok, "second add failed: {second}");
    let second_id = second.split_whitespace().nth(2).unwrap().to_string();
    assert_eq!(first_id, second_id, "printed id must match the stored row");

    let (ok, json) = run(home.path(), &["repo", "list", "proj", "--format", "json"]);
    assert!(ok, "{json}");
    assert!(json.contains("https://example.com/r.git"), "{json}");

    let (ok, out) = run(home.path(), &["repo", "remove", "other", &second_id]);
    assert!(ok, "remove with printed id failed: {out}");
    let (ok, json) = run(home.path(), &["repo", "list", "other", "--format", "json"]);
    assert!(ok, "{json}");
    assert_eq!(json.trim(), "[]");
    // The first project keeps its link and metadata.
    let (ok, json) = run(home.path(), &["repo", "list", "proj", "--format", "json"]);
    assert!(ok, "{json}");
    assert!(json.contains("https://example.com/r.git"), "{json}");
}
