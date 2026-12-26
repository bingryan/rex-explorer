mod git_fixtures;

use std::path::Path;
use std::time::{Duration, Instant};

use git_fixtures::*;
use rex_explorer_core::git::GIT_BIN_ENV;
use rex_explorer_core::git::repo::{Head, Oid, RepositoryContext, discover};
use rex_explorer_core::git::submodule::{
    SubmoduleState, submodule_status, submodule_status_with_budget,
};

fn require_git() -> bool {
    if git_available() {
        true
    } else {
        eprintln!("skipping: git binary not available");
        false
    }
}

/// Local submodule operations need `protocol.file.allow=always` and repo-local
/// identity; both are set here explicitly on the fixture repo.
fn git_allow(dir: &Path, args: &[&str]) -> String {
    let mut full = vec![
        "-c",
        "protocol.file.allow=always",
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.com",
        "-c",
        "commit.gpgsign=false",
    ];
    full.extend_from_slice(args);
    git_ok(dir, &full)
}

fn init_sub_repo(dir: &Path) -> Vec<String> {
    init_empty_repo(dir);
    vec![
        commit_file(dir, "a.txt", "one\n", "sub one", 1_704_067_200),
        commit_file(dir, "a.txt", "two\n", "sub two", 1_704_067_260),
        commit_file(dir, "a.txt", "three\n", "sub three", 1_704_067_320),
    ]
}

fn add_local_submodule(super_root: &Path, sub_path: &Path, rel_path: &str) {
    git_allow(
        super_root,
        &[
            "submodule",
            "add",
            "-q",
            sub_path.to_str().unwrap(),
            rel_path,
        ],
    );
    git_allow(super_root, &["commit", "-q", "-m", "add submodule"]);
}

fn write_script(path: &Path, body: &str) {
    std::fs::write(path, body).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(path).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(path, perms).unwrap();
    }
}

#[test]
fn no_submodules_returns_empty() {
    let _lock = env_lock();
    if !require_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    init_empty_repo(tmp.path());
    commit_file(tmp.path(), "a.txt", "a\n", "init", 1_704_067_200);
    let ctx = discover(tmp.path()).unwrap();
    assert!(submodule_status(&ctx).unwrap().is_empty());
}

#[test]
fn up_to_date_dirty_moved_and_uninitialized_states() {
    let _lock = env_lock();
    if !require_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let sub = tmp.path().join("sub");
    let sub_oids = init_sub_repo(&sub);
    let super_root = tmp.path().join("super");
    init_empty_repo(&super_root);
    commit_file(&super_root, "root.txt", "root\n", "init", 1_704_067_400);
    add_local_submodule(&super_root, &sub, "libs/foo");

    let ctx = discover(&super_root).unwrap();
    let entries = submodule_status(&ctx).unwrap();
    assert_eq!(entries.len(), 1, "{entries:?}");
    let entry = &entries[0];
    assert_eq!(entry.path, "libs/foo");
    assert_eq!(entry.name, "libs/foo");
    assert_eq!(entry.recorded.as_str(), sub_oids[2]);
    assert_eq!(
        entry.checked_out.as_ref().map(Oid::as_str),
        Some(sub_oids[2].as_str())
    );
    assert_eq!(entry.state, SubmoduleState::UpToDate);
    assert!(!entry.dirty);
    assert!(!entry.not_checked);
    assert_eq!(entry.depth, 1);

    // Dirty: tracked modification inside the submodule work tree.
    let sub_work = super_root.join("libs/foo");
    std::fs::write(sub_work.join("a.txt"), "dirty\n").unwrap();
    let entries = submodule_status(&ctx).unwrap();
    assert!(entries[0].dirty, "{entries:?}");
    assert_eq!(entries[0].state, SubmoduleState::UpToDate);
    git_ok(&sub_work, &["checkout", "--", "a.txt"]);

    // Moved: checkout a different commit inside the submodule.
    git_ok(&sub_work, &["checkout", "-q", &sub_oids[0]]);
    let entries = submodule_status(&ctx).unwrap();
    assert_eq!(entries[0].state, SubmoduleState::Moved);
    assert_eq!(
        entries[0].checked_out.as_ref().map(Oid::as_str),
        Some(sub_oids[0].as_str())
    );
    assert_eq!(entries[0].recorded.as_str(), sub_oids[2]);
    git_ok(&sub_work, &["checkout", "-q", &sub_oids[2]]);

    // Uninitialized: clone without --recurse.
    let clone = tmp.path().join("clone");
    git_ok(
        tmp.path(),
        &[
            "-c",
            "protocol.file.allow=always",
            "clone",
            "-q",
            super_root.to_str().unwrap(),
            clone.to_str().unwrap(),
        ],
    );
    let clone_ctx = discover(&clone).unwrap();
    let entries = submodule_status(&clone_ctx).unwrap();
    assert_eq!(entries.len(), 1, "{entries:?}");
    assert_eq!(entries[0].state, SubmoduleState::Uninitialized);
    assert_eq!(entries[0].checked_out, None);
    assert!(!entries[0].dirty);
    assert!(!entries[0].not_checked);
}

#[test]
fn conflict_merge_with_different_gitlinks() {
    let _lock = env_lock();
    if !require_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let sub = tmp.path().join("sub");
    let sub_oids = init_sub_repo(&sub);
    let super_root = tmp.path().join("super");
    init_empty_repo(&super_root);
    commit_file(&super_root, "root.txt", "root\n", "init", 1_704_067_400);
    add_local_submodule(&super_root, &sub, "libs/foo");
    git_allow(&super_root, &["branch", "feature"]);

    let foo = super_root.join("libs/foo");
    // main moves the gitlink to sub_oids[1].
    git_ok(&foo, &["checkout", "-q", &sub_oids[1]]);
    git_allow(&super_root, &["add", "--", "libs/foo"]);
    git_allow(&super_root, &["commit", "-q", "-m", "main sub bump"]);

    // feature moves the gitlink to sub_oids[0].
    git_allow(&super_root, &["checkout", "-q", "feature"]);
    git_ok(&foo, &["checkout", "-q", &sub_oids[0]]);
    git_allow(&super_root, &["add", "--", "libs/foo"]);
    git_allow(&super_root, &["commit", "-q", "-m", "feature sub bump"]);

    git_allow(&super_root, &["checkout", "-q", "main"]);
    let merge = git_raw(
        &super_root,
        &[
            "-c",
            "protocol.file.allow=always",
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "merge",
            "--no-edit",
            "feature",
        ],
    );
    assert!(!merge.status.success(), "expected a gitlink merge conflict");

    let ctx = discover(&super_root).unwrap();
    let entries = submodule_status(&ctx).unwrap();
    assert_eq!(entries.len(), 1, "{entries:?}");
    assert_eq!(entries[0].state, SubmoduleState::Conflict);
    assert_eq!(entries[0].recorded.as_str(), sub_oids[1], "stage 2 (ours)");
    let conflicts = rex_explorer_core::git::conflict::conflict_entries(&ctx).unwrap();
    assert_eq!(conflicts.len(), 1, "{conflicts:?}");
    assert!(conflicts[0].submodule);
}

#[test]
fn nested_submodules_are_listed_only_when_parent_is_initialized() {
    let _lock = env_lock();
    if !require_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let inner = tmp.path().join("inner");
    let inner_oids = init_sub_repo(&inner);

    let middle = tmp.path().join("middle");
    init_empty_repo(&middle);
    commit_file(&middle, "m.txt", "m\n", "middle init", 1_704_067_400);
    add_local_submodule(&middle, &inner, "inner");

    let outer = tmp.path().join("outer");
    init_empty_repo(&outer);
    commit_file(&outer, "o.txt", "o\n", "outer init", 1_704_067_400);
    add_local_submodule(&outer, &middle, "libs/middle");

    let ctx = discover(&outer).unwrap();
    let entries = submodule_status(&ctx).unwrap();
    let paths: Vec<&str> = entries.iter().map(|entry| entry.path.as_str()).collect();
    assert!(paths.contains(&"libs/middle"), "{entries:?}");
    let nested = entries
        .iter()
        .find(|entry| entry.path == "libs/middle/inner")
        .unwrap_or_else(|| panic!("nested row missing: {entries:?}"));
    assert_eq!(nested.depth, 2);
    assert_eq!(nested.recorded.as_str(), inner_oids[2]);
    assert_eq!(nested.state, SubmoduleState::Uninitialized);

    // Initializing nested work trees makes the nested entry UpToDate.
    git_allow(
        &outer,
        &["submodule", "update", "--init", "--recursive", "-q"],
    );
    let entries = submodule_status(&ctx).unwrap();
    let nested = entries
        .iter()
        .find(|entry| entry.path == "libs/middle/inner")
        .unwrap();
    assert_eq!(nested.state, SubmoduleState::UpToDate);
    assert_eq!(
        nested.checked_out.as_ref().map(Oid::as_str),
        Some(inner_oids[2].as_str())
    );
}

#[test]
fn missing_gitmodules_falls_back_to_path_and_strips_url_credentials() {
    let _lock = env_lock();
    if !require_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let sub = tmp.path().join("sub");
    let sub_oids = init_sub_repo(&sub);
    let super_root = tmp.path().join("super");
    init_empty_repo(&super_root);
    commit_file(&super_root, "root.txt", "root\n", "init", 1_704_067_400);
    add_local_submodule(&super_root, &sub, "vendor/lib");

    // Credentials in the configured URL never surface.
    git_ok(
        &super_root,
        &[
            "config",
            "-f",
            ".gitmodules",
            "submodule.vendor/lib.url",
            "https://user:supersecret@example.com/repo.git",
        ],
    );
    let ctx = discover(&super_root).unwrap();
    let entries = submodule_status(&ctx).unwrap();
    assert_eq!(
        entries[0].url.as_deref(),
        Some("https://example.com/repo.git")
    );

    // Remove .gitmodules: the gitlink remains and the name falls back to path.
    git_ok(&super_root, &["rm", "-q", "-f", ".gitmodules"]);
    git_allow(&super_root, &["commit", "-q", "-m", "drop .gitmodules"]);
    let entries = submodule_status(&ctx).unwrap();
    assert_eq!(entries.len(), 1, "{entries:?}");
    assert_eq!(entries[0].path, "vendor/lib");
    assert_eq!(entries[0].name, "vendor/lib");
    assert_eq!(entries[0].url, None);
    assert_eq!(entries[0].recorded.as_str(), sub_oids[2]);
}

#[test]
fn deinit_submodule_is_uninitialized_without_nested_rows() {
    let _lock = env_lock();
    if !require_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let sub = tmp.path().join("sub");
    init_sub_repo(&sub);
    let super_root = tmp.path().join("super");
    init_empty_repo(&super_root);
    commit_file(&super_root, "root.txt", "root\n", "init", 1_704_067_400);
    add_local_submodule(&super_root, &sub, "libs/foo");

    // Deinit removes the work tree's `.git` while leaving `.git/modules/...`
    // behind; the entry must not fall back to the superproject.
    git_allow(
        &super_root,
        &["submodule", "deinit", "-q", "-f", "--", "libs/foo"],
    );
    let ctx = discover(&super_root).unwrap();
    let entries = submodule_status(&ctx).unwrap();
    assert_eq!(entries.len(), 1, "{entries:?}");
    assert_eq!(entries[0].path, "libs/foo");
    assert_eq!(entries[0].state, SubmoduleState::Uninitialized);
    assert_eq!(entries[0].checked_out, None);
    assert!(!entries[0].dirty, "{entries:?}");
    assert!(!entries[0].not_checked);
    assert!(
        entries.iter().all(|entry| entry.path == "libs/foo"),
        "deinit'd submodule must not recurse into the superproject: {entries:?}"
    );
}

#[test]
fn unsafe_gitmodules_names_show_uninitialized() {
    let _lock = env_lock();
    if !require_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let sub = tmp.path().join("sub");
    init_sub_repo(&sub);
    let super_root = tmp.path().join("super");
    init_empty_repo(&super_root);
    commit_file(&super_root, "root.txt", "root\n", "init", 1_704_067_400);
    add_local_submodule(&super_root, &sub, "libs/foo");
    let ctx = discover(&super_root).unwrap();

    for name in ["../evil", "/tmp/evil"] {
        std::fs::write(
            super_root.join(".gitmodules"),
            format!("[submodule \"{name}\"]\n\tpath = libs/foo\n\turl = ./sub\n"),
        )
        .unwrap();
        let entries = submodule_status(&ctx).unwrap();
        assert_eq!(entries.len(), 1, "{name}: {entries:?}");
        assert_eq!(entries[0].state, SubmoduleState::Uninitialized, "{name}");
        assert_eq!(entries[0].checked_out, None, "{name}");
        assert_eq!(entries[0].name, "libs/foo", "{name}");
    }
}

#[test]
fn submodule_probes_disable_fsmonitor_and_ignore_nested_status() {
    let _lock = env_lock();
    if !require_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let sub = tmp.path().join("sub");
    init_sub_repo(&sub);
    let super_root = tmp.path().join("super");
    init_empty_repo(&super_root);
    commit_file(&super_root, "root.txt", "root\n", "init", 1_704_067_400);
    add_local_submodule(&super_root, &sub, "libs/foo");

    let marker = tmp.path().join("fsmonitor-ran");
    let monitor = tmp.path().join("fsmonitor.sh");
    write_script(
        &monitor,
        &format!("#!/bin/sh\ntouch '{}'\nexit 1\n", marker.display()),
    );
    let foo = super_root.join("libs/foo");
    git_ok(
        &foo,
        &["config", "core.fsmonitor", monitor.to_str().unwrap()],
    );

    let ctx = discover(&super_root).unwrap();
    let entries = submodule_status(&ctx).unwrap();
    assert_eq!(entries[0].state, SubmoduleState::UpToDate, "{entries:?}");
    assert!(
        !marker.exists(),
        "submodule probes must run with core.fsmonitor=false"
    );
}

#[test]
fn budget_applies_to_gitlinks_and_gitmodules_probes() {
    let _lock = env_lock();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("super");
    std::fs::create_dir_all(root.join("libs/foo")).unwrap();
    std::fs::write(
        root.join("libs/foo/.git"),
        "gitdir: ../../.git/modules/libs/foo\n",
    )
    .unwrap();
    std::fs::write(root.join(".gitmodules"), "[submodule \"libs/foo\"]\n").unwrap();
    let oid = "0123456789abcdef0123456789abcdef01234567";
    let ctx = RepositoryContext {
        root: root.clone(),
        git_dir: root.join(".git"),
        head: Head::Unborn("main".into()),
        upstream: None,
    };

    // Slow `config` consumes the budget passed to read_gitmodules.
    let slow_config = tmp.path().join("slow-config-git");
    write_script(
        &slow_config,
        &format!(
            "#!/bin/sh\ncase \" $* \" in\n  *\" ls-files \"*) printf '160000 {oid} 0\\tlibs/foo\\000'; exit 0 ;;\n  *\" config \"*) sleep 30 ;;\n  *) exit 1 ;;\nesac\n"
        ),
    );
    {
        let _env = EnvGuard::set(GIT_BIN_ENV, slow_config.to_str().unwrap());
        let started = Instant::now();
        let entries = submodule_status_with_budget(&ctx, Duration::from_secs(1)).unwrap();
        let elapsed = started.elapsed();
        assert_eq!(entries.len(), 1, "{entries:?}");
        assert!(entries[0].not_checked, "{entries:?}");
        assert!(
            elapsed < Duration::from_secs(3),
            "read_gitmodules must honor the budget, took {elapsed:?}"
        );
    }

    // Slow `ls-files` consumes the budget passed to list_gitlinks.
    let slow_ls_files = tmp.path().join("slow-ls-git");
    write_script(&slow_ls_files, "#!/bin/sh\nsleep 30\n");
    {
        let _env = EnvGuard::set(GIT_BIN_ENV, slow_ls_files.to_str().unwrap());
        let started = Instant::now();
        let result = submodule_status_with_budget(&ctx, Duration::from_secs(1));
        let elapsed = started.elapsed();
        assert!(result.is_err(), "{result:?}");
        assert!(
            elapsed < Duration::from_secs(3),
            "list_gitlinks must honor the budget, took {elapsed:?}"
        );
    }
}

#[test]
fn budget_exhaustion_marks_remaining_entries_not_checked() {
    let _lock = env_lock();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("super");
    std::fs::create_dir_all(root.join(".git")).unwrap();
    std::fs::create_dir_all(root.join("libs/foo")).unwrap();
    std::fs::write(
        root.join("libs/foo/.git"),
        "gitdir: ../../.git/modules/libs/foo\n",
    )
    .unwrap();
    let oid = "0123456789abcdef0123456789abcdef01234567";
    let fake = tmp.path().join("fake-git");
    write_script(
        &fake,
        &format!(
            "#!/bin/sh\ncase \" $* \" in\n  *\" ls-files \"*) printf '160000 {oid} 0\\tlibs/foo\\000'; exit 0 ;;\n  *\" config \"*) exit 1 ;;\n  *\" rev-parse \"*|*\" status \"*) sleep 30 ;;\n  *) exit 0 ;;\nesac\n"
        ),
    );
    let _env = EnvGuard::set(GIT_BIN_ENV, fake.to_str().unwrap());
    let ctx = RepositoryContext {
        root: root.clone(),
        git_dir: root.join(".git"),
        head: Head::Unborn("main".into()),
        upstream: None,
    };
    let started = Instant::now();
    let entries = submodule_status_with_budget(&ctx, Duration::from_secs(1)).unwrap();
    let elapsed = started.elapsed();
    assert_eq!(entries.len(), 1, "{entries:?}");
    assert!(entries[0].not_checked, "entry must be reported not checked");
    assert_eq!(entries[0].checked_out, None);
    assert_eq!(entries[0].state, SubmoduleState::Uninitialized);
    assert!(
        elapsed < Duration::from_secs(3),
        "overall budget must bound the probe, took {elapsed:?}"
    );
}
