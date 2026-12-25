mod git_fixtures;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use git_fixtures::*;
use rex_explorer_core::git::GitError;
use rex_explorer_core::git::exec::CancelToken;
use rex_explorer_core::git::repo::{Oid, RepositoryContext, discover};
use rex_explorer_core::git::tag::{TagKind, create_tag, delete_local_tag, push_tag, tag_details};

struct Fixture {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    bare: PathBuf,
    a: Oid,
    b: Oid,
}

fn fixture() -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    let a = Oid::new(&commit_file(&root, "a.txt", "A\n", "A", 1_704_067_200)).unwrap();
    let b = Oid::new(&commit_file(&root, "b.txt", "B\n", "B", 1_704_067_260)).unwrap();
    let bare = tmp.path().join("origin.git");
    std::fs::create_dir_all(&bare).unwrap();
    git_ok(&bare, &["init", "-q", "--bare", "-b", "main"]);
    git_ok(&root, &["remote", "add", "origin", bare.to_str().unwrap()]);
    Fixture {
        _tmp: tmp,
        root,
        bare,
        a,
        b,
    }
}

fn ctx(fixture: &Fixture) -> RepositoryContext {
    discover(&fixture.root).unwrap()
}

fn remote_ref(bare: &Path, name: &str) -> Option<String> {
    let out = git_raw(bare, &["rev-parse", "--verify", "--quiet", name]);
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

#[test]
fn create_lightweight_and_annotated_tags_with_multiline_message() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let fixture = fixture();
    let ctx = ctx(&fixture);

    create_tag(&ctx, "v0.1.0", &fixture.a, None).unwrap();
    assert_eq!(
        git_ok(&fixture.root, &["rev-parse", "refs/tags/v0.1.0"]).trim(),
        fixture.a.as_str()
    );
    assert_eq!(
        git_ok(&fixture.root, &["cat-file", "-t", "refs/tags/v0.1.0"]).trim(),
        "commit",
        "lightweight tag points directly at the commit"
    );

    let message = "Release v0.2.0\n\n- first line\n- second line";
    create_tag(&ctx, "release/v0.2.0", &fixture.b, Some(message)).unwrap();
    assert_eq!(
        git_ok(
            &fixture.root,
            &["cat-file", "-t", "refs/tags/release/v0.2.0"]
        )
        .trim(),
        "tag"
    );
    let stored = git_ok(
        &fixture.root,
        &[
            "-c",
            "core.pager=cat",
            "tag",
            "-l",
            "-n99",
            "release/v0.2.0",
        ],
    );
    assert!(stored.contains("Release v0.2.0"), "{stored:?}");
    assert!(stored.contains("- second line"), "{stored:?}");
    assert_eq!(
        git_ok(
            &fixture.root,
            &["rev-parse", "refs/tags/release/v0.2.0^{commit}"]
        )
        .trim(),
        fixture.b.as_str()
    );

    let light = tag_details(&ctx, "v0.1.0").unwrap();
    assert_eq!(light.kind, TagKind::Lightweight);
    assert_eq!(light.ref_oid, fixture.a);
    assert_eq!(light.target, fixture.a);
    assert!(light.tagger.is_none());
    assert!(light.message.is_none());

    let annotated = tag_details(&ctx, "release/v0.2.0").unwrap();
    assert_eq!(annotated.kind, TagKind::Annotated);
    assert_eq!(annotated.target, fixture.b);
    assert_ne!(annotated.ref_oid, fixture.b);
    let tagger = annotated.tagger.expect("annotated tag has a tagger");
    assert!(tagger.contains("Test"), "{tagger:?}");
    assert!(tagger.contains("test@example.com"), "{tagger:?}");
    assert_eq!(annotated.message.as_deref(), Some(message));

    // Leading `#` lines are part of the message, not comments to strip.
    let hash_message = "#123 fix login\n\nbody";
    create_tag(&ctx, "issue-123", &fixture.a, Some(hash_message)).unwrap();
    let stored_hash = tag_details(&ctx, "issue-123").unwrap();
    assert_eq!(stored_hash.kind, TagKind::Annotated);
    assert_eq!(stored_hash.message.as_deref(), Some(hash_message));
}

#[test]
fn annotated_tag_message_ends_with_exactly_one_newline() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let fixture = fixture();
    let ctx = ctx(&fixture);
    create_tag(
        &ctx,
        "v1",
        &fixture.a,
        Some("# keep this line\nsubject\n\n\n"),
    )
    .unwrap();
    let raw = git_ok(&fixture.root, &["cat-file", "tag", "refs/tags/v1"]);
    let (_, body) = raw
        .split_once("\n\n")
        .expect("tag object has a message body");
    assert_eq!(body, "# keep this line\nsubject\n");
}

#[test]
fn signed_annotated_tag_verifies_with_ssh_signing() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    if std::process::Command::new("ssh-keygen").output().is_err() {
        return;
    }
    let fixture = fixture();
    let ctx = ctx(&fixture);

    let key_dir = fixture._tmp.path().join("ssh");
    std::fs::create_dir_all(&key_dir).unwrap();
    let key = key_dir.join("id_ed25519");
    let out = std::process::Command::new("ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", "", "-f"])
        .arg(&key)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "ssh-keygen failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let public_key = key.with_extension("pub");
    let public_key_text = std::fs::read_to_string(&public_key).unwrap();
    let allowed_signers = key_dir.join("allowed_signers");
    std::fs::write(
        &allowed_signers,
        format!("test@example.com {}\n", public_key_text.trim()),
    )
    .unwrap();

    git_ok(&fixture.root, &["config", "gpg.format", "ssh"]);
    git_ok(
        &fixture.root,
        &["config", "user.signingkey", public_key.to_str().unwrap()],
    );
    git_ok(
        &fixture.root,
        &[
            "config",
            "gpg.ssh.allowedSignersFile",
            allowed_signers.to_str().unwrap(),
        ],
    );
    git_ok(&fixture.root, &["config", "tag.gpgSign", "true"]);

    create_tag(
        &ctx,
        "signed-v1",
        &fixture.b,
        Some("signed release\nwith body"),
    )
    .unwrap();
    let verify = git_raw(&fixture.root, &["tag", "-v", "signed-v1"]);
    assert!(
        verify.status.success(),
        "git tag -v failed: {}",
        String::from_utf8_lossy(&verify.stderr)
    );

    let raw = git_ok(&fixture.root, &["cat-file", "tag", "refs/tags/signed-v1"]);
    assert!(
        raw.contains("with body\n-----BEGIN SSH SIGNATURE-----"),
        "signature must start on its own line: {raw:?}"
    );
}

#[test]
fn create_refuses_invalid_and_existing_tag_names() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let fixture = fixture();
    let ctx = ctx(&fixture);

    for name in ["", "a..b", "-x", "@{1}", "x.lock", "with space", "trail."] {
        let err = create_tag(&ctx, name, &fixture.a, None)
            .expect_err(&format!("name {name:?} must be refused"));
        let message = err.to_string().to_ascii_lowercase();
        assert!(
            message.contains("invalid tag name") || message.contains("not a valid tag name"),
            "unexpected error for {name:?}: {message}"
        );
    }
    assert_eq!(
        git_ok(&fixture.root, &["tag", "-l"]).trim(),
        "",
        "no tag may be created for an invalid name"
    );

    create_tag(&ctx, "v1", &fixture.a, None).unwrap();
    let err = create_tag(&ctx, "v1", &fixture.b, None).expect_err("existing tag must be refused");
    assert!(err.to_string().contains("already exists"), "{err}");
    assert_eq!(
        git_ok(&fixture.root, &["rev-parse", "refs/tags/v1"]).trim(),
        fixture.a.as_str(),
        "existing tag must keep its original target"
    );

    let missing = Oid::new("deadbeefdeadbeefdeadbeefdeadbeefdeadbeef").unwrap();
    assert!(create_tag(&ctx, "v2", &missing, None).is_err());
    assert_eq!(remote_ref(&fixture.bare, "refs/tags/v2"), None);
}

#[test]
fn delete_local_tag_refuses_a_moved_target() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let fixture = fixture();
    let ctx = ctx(&fixture);
    create_tag(&ctx, "v1", &fixture.a, None).unwrap();

    let err = delete_local_tag(&ctx, "v1", &fixture.b).expect_err("stale target must be refused");
    let message = err.to_string();
    assert!(message.contains("now points to"), "{message}");
    assert!(message.contains("confirm again"), "{message}");
    assert_eq!(
        git_ok(&fixture.root, &["rev-parse", "refs/tags/v1"]).trim(),
        fixture.a.as_str(),
        "tag must not be deleted when its target moved"
    );

    delete_local_tag(&ctx, "v1", &fixture.a).unwrap();
    assert_eq!(remote_ref(&fixture.root, "refs/tags/v1"), None);
    assert!(delete_local_tag(&ctx, "v1", &fixture.a).is_err());
}

#[test]
fn delete_local_tag_refuses_a_recreated_annotation_at_the_same_commit() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let fixture = fixture();
    let ctx = ctx(&fixture);
    create_tag(&ctx, "v1", &fixture.a, Some("first annotation")).unwrap();
    let old_oid = tag_details(&ctx, "v1").unwrap().ref_oid;
    assert_ne!(old_oid, fixture.a);

    git_ok(&fixture.root, &["tag", "-d", "v1"]);
    create_tag(&ctx, "v1", &fixture.a, Some("second annotation")).unwrap();
    let new_oid = tag_details(&ctx, "v1").unwrap().ref_oid;
    assert_ne!(old_oid, new_oid);

    let err = delete_local_tag(&ctx, "v1", &old_oid)
        .expect_err("a re-annotated tag must not be deleted with the old confirmation");
    let message = err.to_string();
    assert!(message.contains("now points to"), "{message}");
    assert!(message.contains("confirm again"), "{message}");
    assert_eq!(
        tag_details(&ctx, "v1").unwrap().ref_oid,
        new_oid,
        "the re-created tag must still exist"
    );

    delete_local_tag(&ctx, "v1", &new_oid).unwrap();
    assert_eq!(remote_ref(&fixture.root, "refs/tags/v1"), None);
}

#[test]
fn push_tag_updates_a_local_bare_remote() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let fixture = fixture();
    let ctx = ctx(&fixture);
    create_tag(&ctx, "v1", &fixture.a, None).unwrap();
    create_tag(&ctx, "v2", &fixture.b, Some("annotated")).unwrap();

    push_tag(&ctx, "origin", "v1", None).unwrap();
    push_tag(&ctx, "origin", "v2", None).unwrap();
    assert_eq!(
        remote_ref(&fixture.bare, "refs/tags/v1").as_deref(),
        Some(fixture.a.as_str())
    );
    assert_eq!(
        remote_ref(&fixture.bare, "refs/tags/v2^{commit}").as_deref(),
        Some(fixture.b.as_str())
    );
}

#[test]
fn push_tag_ignores_push_follow_tags_config() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let fixture = fixture();
    let ctx = ctx(&fixture);
    create_tag(&ctx, "v1", &fixture.a, Some("one")).unwrap();
    create_tag(&ctx, "v2", &fixture.a, Some("two")).unwrap();
    git_ok(&fixture.root, &["config", "push.followTags", "true"]);

    push_tag(&ctx, "origin", "v1", None).unwrap();
    assert_eq!(
        remote_ref(&fixture.bare, "refs/tags/v1^{commit}").as_deref(),
        Some(fixture.a.as_str())
    );
    assert_eq!(
        remote_ref(&fixture.bare, "refs/tags/v2"),
        None,
        "push.followTags must not push other tags"
    );
}

#[test]
fn push_tag_rejects_a_remote_tag_at_another_target_without_forcing() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let fixture = fixture();
    let ctx = ctx(&fixture);
    create_tag(&ctx, "v1", &fixture.a, None).unwrap();
    push_tag(&ctx, "origin", "v1", None).unwrap();

    // Recreate the local tag at B and try to push over the existing remote tag.
    delete_local_tag(&ctx, "v1", &fixture.a).unwrap();
    create_tag(&ctx, "v1", &fixture.b, None).unwrap();
    let err = push_tag(&ctx, "origin", "v1", None).expect_err("remote tag conflict must fail");
    let message = err.to_string();
    assert!(
        message.contains("rejected") || message.contains("already exists"),
        "git's message should surface: {message}"
    );
    assert_eq!(
        remote_ref(&fixture.bare, "refs/tags/v1").as_deref(),
        Some(fixture.a.as_str()),
        "the remote tag must not be overwritten"
    );
}

#[test]
fn push_tag_refuses_a_mirror_remote() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let fixture = fixture();
    let ctx = ctx(&fixture);
    create_tag(&ctx, "v1", &fixture.a, None).unwrap();
    git_ok(&fixture.root, &["config", "remote.origin.mirror", "true"]);

    let err = push_tag(&ctx, "origin", "v1", None).expect_err("mirror remote must be refused");
    let message = err.to_string();
    assert!(message.contains("mirror"), "{message}");
    assert_eq!(remote_ref(&fixture.bare, "refs/tags/v1"), None);
}

#[test]
fn push_tag_strips_credentials_from_error_text() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let fixture = fixture();
    let ctx = ctx(&fixture);
    create_tag(&ctx, "v1", &fixture.a, None).unwrap();
    git_ok(
        &fixture.root,
        &[
            "remote",
            "set-url",
            "origin",
            "https://user:hunter2@127.0.0.1:9/x.git",
        ],
    );

    let err = push_tag(&ctx, "origin", "v1", None).expect_err("unreachable remote must fail");
    let message = err.to_string();
    assert!(!message.contains("hunter2"), "{message}");
    assert!(!message.contains("user:"), "{message}");
    assert!(
        message.contains("https://127.0.0.1:9/x.git") || message.contains("127.0.0.1"),
        "sanitized host should remain visible: {message}"
    );
}

#[test]
fn create_lightweight_tag_refuses_when_tag_gpg_sign_is_on() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let fixture = fixture();
    let ctx = ctx(&fixture);
    git_ok(&fixture.root, &["config", "tag.gpgSign", "true"]);

    let err = create_tag(&ctx, "v1", &fixture.a, None)
        .expect_err("lightweight creation must be refused under tag.gpgSign");
    match err {
        GitError::Failed { code: None, stderr } => assert_eq!(
            stderr,
            "tag.gpgSign is on: enter a message to create a signed annotated tag"
        ),
        other => panic!("unexpected error: {other:?}"),
    }
    assert_eq!(remote_ref(&fixture.root, "refs/tags/v1"), None);
}

#[test]
fn create_tag_fails_fast_when_signing_is_unavailable() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let fixture = fixture();
    let ctx = ctx(&fixture);
    git_ok(&fixture.root, &["config", "tag.gpgSign", "true"]);
    git_ok(&fixture.root, &["config", "gpg.program", "/bin/false"]);

    let started = Instant::now();
    let err = create_tag(&ctx, "signed", &fixture.a, Some("signed tag"))
        .expect_err("failing signing program must fail the tag");
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "signing failure must not hang: {:?}",
        started.elapsed()
    );
    let message = err.to_string().to_ascii_lowercase();
    assert!(
        message.contains("sign") || message.contains("gpg") || message.contains("failed"),
        "{message}"
    );
    assert_eq!(remote_ref(&fixture.root, "refs/tags/signed"), None);
}

#[test]
fn push_tag_respects_a_cancelled_token() {
    let _lock = env_lock();
    if !git_available() {
        return;
    }
    let fixture = fixture();
    let ctx = ctx(&fixture);
    create_tag(&ctx, "v1", &fixture.a, None).unwrap();
    let token = CancelToken::new();
    token.cancel();
    let err = push_tag(&ctx, "origin", "v1", Some(token)).expect_err("cancelled push must fail");
    assert!(matches!(err, GitError::Cancelled { .. }), "{err:?}");
    assert_eq!(remote_ref(&fixture.bare, "refs/tags/v1"), None);
}
