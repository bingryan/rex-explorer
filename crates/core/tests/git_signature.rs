mod git_fixtures;

use std::io::Write;
use std::process::{Command, Stdio};

use git_fixtures::*;
use rex_explorer_core::git::commit::{SignatureValidity, signature};
use rex_explorer_core::git::repo::{Oid, discover};

fn require_git() -> bool {
    if git_available() {
        true
    } else {
        eprintln!("skipping: git binary not available");
        false
    }
}

#[test]
fn unsigned_commit_has_none_validity() {
    if !require_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    init_empty_repo(root);
    let oid = commit_file(root, "a.txt", "a\n", "unsigned", 1_704_067_200);
    let ctx = discover(root).unwrap();
    let status = signature(&ctx, &Oid::new(&oid).unwrap());
    assert_eq!(status.validity, SignatureValidity::None);
    assert!(status.signer.is_none());
    assert!(status.key.is_none());
    assert!(status.fingerprint.is_none());
}

#[test]
fn failing_gpg_program_reports_unavailable_without_error() {
    if !require_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    init_empty_repo(root);
    let base = commit_file(root, "a.txt", "a\n", "base", 1_704_067_200);
    let raw = git_ok(root, &["cat-file", "commit", &base]);
    let (headers, message) = raw.split_once("\n\n").expect("commit headers");
    let signed_body = format!(
        "{headers}\ngpgsig -----BEGIN PGP SIGNATURE-----\n \n fake\n -----END PGP SIGNATURE-----\n\n{message}"
    );
    let mut child = Command::new("git")
        .current_dir(root)
        .args(["hash-object", "-t", "commit", "-w", "--stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(signed_body.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let oid = String::from_utf8_lossy(&out.stdout).trim().to_string();
    git_ok(root, &["update-ref", "HEAD", &oid]);
    let failing_gpg = tmp.path().join("failing-gpg");
    std::fs::write(&failing_gpg, "#!/bin/sh\nexit 1\n").unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(&failing_gpg).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&failing_gpg, perms).unwrap();
    }
    git_ok(
        root,
        &["config", "gpg.program", failing_gpg.to_str().unwrap()],
    );
    let ctx = discover(root).unwrap();
    let status = signature(&ctx, &Oid::new(&oid).unwrap());
    assert_eq!(
        status.validity,
        SignatureValidity::CannotCheck,
        "gpg failure must degrade to unavailable: {status:?}"
    );
}

#[test]
fn ssh_signed_commit_is_good_with_allowed_signers_and_unknown_without() {
    if !require_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    let key = tmp.path().join("id_ed25519");
    let generated = Command::new("ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", "", "-f"])
        .arg(&key)
        .output();
    let Ok(generated) = generated else {
        eprintln!("skipping: ssh-keygen not available");
        return;
    };
    if !generated.status.success() {
        eprintln!("skipping: ssh-keygen failed");
        return;
    }
    let pubkey = std::fs::read_to_string(key.with_extension("pub")).unwrap();
    let allowed = tmp.path().join("allowed_signers");
    std::fs::write(&allowed, format!("test@example.com {}\n", pubkey.trim())).unwrap();
    git_ok(&root, &["config", "gpg.format", "ssh"]);
    git_ok(&root, &["config", "user.signingkey", key.to_str().unwrap()]);
    git_ok(
        &root,
        &[
            "config",
            "gpg.ssh.allowedSignersFile",
            allowed.to_str().unwrap(),
        ],
    );
    std::fs::write(root.join("a.txt"), "a\n").unwrap();
    git_ok(&root, &["add", "a.txt"]);
    let committed = Command::new("git")
        .current_dir(&root)
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-S",
            "-q",
            "-m",
            "signed",
        ])
        .output()
        .unwrap();
    if !committed.status.success() {
        eprintln!(
            "skipping: git cannot create SSH-signed commits: {}",
            String::from_utf8_lossy(&committed.stderr)
        );
        return;
    }
    let oid = Oid::new(git_ok(&root, &["rev-parse", "HEAD"]).trim()).unwrap();
    let ctx = discover(&root).unwrap();
    let good = signature(&ctx, &oid);
    assert_eq!(
        good.validity,
        SignatureValidity::Good,
        "allowed signers should verify: {good:?}"
    );
    assert!(good.signer.is_some(), "signer should be reported: {good:?}");

    git_ok(&root, &["config", "--unset", "gpg.ssh.allowedSignersFile"]);
    let unchecked = signature(&ctx, &oid);
    assert!(
        matches!(
            unchecked.validity,
            SignatureValidity::Unknown | SignatureValidity::CannotCheck
        ),
        "without allowed signers U/E is expected: {unchecked:?}"
    );
}

fn make_ssh_signed_repo(
    tmp: &tempfile::TempDir,
    allowed: Option<&str>,
) -> Option<(
    std::path::PathBuf,
    rex_explorer_core::git::repo::RepositoryContext,
    Oid,
)> {
    let root = tmp.path().join("repo");
    init_empty_repo(&root);
    let key = tmp.path().join("id_ed25519");
    let generated = Command::new("ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", "", "-f"])
        .arg(&key)
        .output()
        .ok()?;
    if !generated.status.success() {
        eprintln!("skipping: ssh-keygen failed");
        return None;
    }
    let pubkey = std::fs::read_to_string(key.with_extension("pub")).ok()?;
    let allowed_path = tmp.path().join("allowed_signers");
    let content = match allowed {
        Some(extra) => format!("test@example.com {} {extra}\n", pubkey.trim()),
        None => format!("test@example.com {}\n", pubkey.trim()),
    };
    std::fs::write(&allowed_path, content).ok()?;
    git_ok(&root, &["config", "gpg.format", "ssh"]);
    git_ok(&root, &["config", "user.signingkey", key.to_str()?]);
    git_ok(
        &root,
        &[
            "config",
            "gpg.ssh.allowedSignersFile",
            allowed_path.to_str()?,
        ],
    );
    std::fs::write(root.join("a.txt"), "a\n").ok()?;
    git_ok(&root, &["add", "a.txt"]);
    let committed = Command::new("git")
        .current_dir(&root)
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-S",
            "-q",
            "-m",
            "signed",
        ])
        .output()
        .ok()?;
    if !committed.status.success() {
        eprintln!(
            "skipping: git cannot create SSH-signed commits: {}",
            String::from_utf8_lossy(&committed.stderr)
        );
        return None;
    }
    let oid = Oid::new(git_ok(&root, &["rev-parse", "HEAD"]).trim()).unwrap();
    let ctx = discover(&root).ok()?;
    Some((root, ctx, oid))
}

#[test]
fn show_signature_config_cannot_turn_an_empty_allowed_signers_check_into_good() {
    if !require_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let Some((root, ctx, oid)) = make_ssh_signed_repo(&tmp, Some("")) else {
        return;
    };
    let allowed = tmp.path().join("allowed_signers");
    std::fs::write(&allowed, "").unwrap();
    git_ok(&root, &["config", "log.showSignature", "true"]);
    let status = signature(&ctx, &oid);
    assert_eq!(
        status.validity,
        SignatureValidity::Unknown,
        "empty allowed signers with log.showSignature must stay Unknown: {status:?}"
    );
}

#[test]
fn failing_ssh_program_reports_unavailable_without_error() {
    if !require_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let Some((root, ctx, oid)) = make_ssh_signed_repo(&tmp, None) else {
        return;
    };
    let failing = tmp.path().join("failing-ssh");
    std::fs::write(&failing, "#!/bin/sh\nexit 1\n").unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(&failing).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&failing, perms).unwrap();
    }
    git_ok(
        &root,
        &["config", "gpg.ssh.program", failing.to_str().unwrap()],
    );
    let status = signature(&ctx, &oid);
    assert_eq!(
        status.validity,
        SignatureValidity::CannotCheck,
        "failing ssh program must degrade to unavailable: {status:?}"
    );
}
