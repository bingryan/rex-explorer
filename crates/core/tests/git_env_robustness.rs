mod git_fixtures;

use git_fixtures::*;
use rex_explorer_core::git::GIT_BIN_ENV;
use rex_explorer_core::git::commit::{LogQuery, log_page, show};

fn fake_git_script(path: &std::path::Path, body: &str) {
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
fn log_and_show_pass_no_show_signature_to_git() {
    let _lock = env_lock();
    let tmp = tempfile::tempdir().unwrap();
    let fake = tmp.path().join("fake-git");
    fake_git_script(
        &fake,
        r#"#!/bin/sh
has_sig=0
is_log=0
is_show=0
is_diff_tree=0
for a in "$@"; do
  [ "$a" = "--no-show-signature" ] && has_sig=1
  [ "$a" = "log" ] && is_log=1
  [ "$a" = "show" ] && is_show=1
  [ "$a" = "diff-tree" ] && is_diff_tree=1
done
if [ "$is_diff_tree" = 1 ]; then
  case " $* " in
    *" --name-status "*) printf 'A\000x.txt\000' ;;
    *" --numstat "*) printf '1\t0\tx.txt\000' ;;
  esac
  exit 0
fi
if [ "$is_log" = 1 ] || [ "$is_show" = 1 ]; then
  if [ "$has_sig" = 0 ]; then printf 'gpg: Signature made whatever\n'; fi
  case " $* " in
    *" --format=%B "*) printf 'subject\n\nbody line\n'; exit 0 ;;
  esac
  printf '0123456789abcdef0123456789abcdef01234567\000\000Author\000a@b\0001704067200\000\000subject\000'
fi
exit 0
"#,
    );
    let _env = EnvGuard::set(GIT_BIN_ENV, fake.to_str().unwrap());
    let ctx = rex_explorer_core::git::repo::RepositoryContext {
        root: tmp.path().to_path_buf(),
        git_dir: tmp.path().join(".git"),
        head: rex_explorer_core::git::repo::Head::Branch("main".into()),
        upstream: None,
    };
    let page = log_page(&ctx, LogQuery::default()).expect("log passes --no-show-signature");
    assert_eq!(page.commits.len(), 1);
    assert_eq!(page.commits[0].subject, "subject");
    let oid = page.commits[0].id.clone();
    let detail = show(&ctx, &oid).expect("show passes --no-show-signature");
    assert_eq!(detail.commit.subject, "subject");
    assert_eq!(detail.commit.body.as_deref(), Some("body line"));
    assert_eq!(detail.files.len(), 1);
}

#[test]
fn malformed_log_field_count_is_a_parse_error() {
    let _lock = env_lock();
    let tmp = tempfile::tempdir().unwrap();
    let fake = tmp.path().join("fake-git");
    fake_git_script(
        &fake,
        "#!/bin/sh\nfor a in \"$@\"; do [ \"$a\" = log ] && { printf 'only\\000two\\000'; exit 0; }; done\nexit 0\n",
    );
    let _env = EnvGuard::set(GIT_BIN_ENV, fake.to_str().unwrap());
    let ctx = rex_explorer_core::git::repo::RepositoryContext {
        root: tmp.path().to_path_buf(),
        git_dir: tmp.path().join(".git"),
        head: rex_explorer_core::git::repo::Head::Branch("main".into()),
        upstream: None,
    };
    let err = log_page(&ctx, LogQuery::default()).expect_err("wrong field count must fail");
    assert!(
        matches!(err, rex_explorer_core::git::GitError::Parse { .. }),
        "expected Parse, got {err:?}"
    );
}
