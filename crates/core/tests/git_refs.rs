mod git_fixtures;

use git_fixtures::*;
use rex_explorer_core::git::refs::{RefKind, refs, stashes};
use rex_explorer_core::git::repo::{Oid, decorations, discover};

fn require_git() -> bool {
    if git_available() {
        true
    } else {
        eprintln!("skipping: git binary not available");
        false
    }
}

fn find_ref<'a>(
    refs: &'a [rex_explorer_core::git::refs::GitRef],
    name: &str,
    kind: RefKind,
) -> &'a rex_explorer_core::git::refs::GitRef {
    refs.iter()
        .find(|r| r.name == name && r.kind == kind)
        .unwrap_or_else(|| panic!("missing {kind:?} ref {name}: {refs:?}"))
}

#[test]
fn refs_lists_branches_tags_and_peels_annotated_tag() {
    if !require_git() {
        return;
    }
    let demo = demo_repo();
    let ctx = discover(&demo.root).unwrap();
    let refs = refs(&ctx).expect("refs");

    assert_eq!(
        find_ref(&refs, "HEAD", RefKind::Head).target.as_str(),
        demo.oid("L")
    );
    assert_eq!(
        find_ref(&refs, "main", RefKind::LocalBranch)
            .target
            .as_str(),
        demo.oid("L")
    );
    for branch in [
        "feature/graph",
        "feature/diff",
        "hotfix/lock",
        "feature/stash",
    ] {
        assert!(
            refs.iter()
                .any(|r| r.name == branch && r.kind == RefKind::LocalBranch),
            "missing branch {branch}: {refs:?}"
        );
    }
    assert_eq!(
        find_ref(&refs, "v0.1.0", RefKind::Tag).target.as_str(),
        demo.oid("B")
    );
    assert_eq!(
        find_ref(&refs, "v0.2.0", RefKind::Tag).target.as_str(),
        demo.oid("M1")
    );
    // v0.3.0 is annotated on J; the target must be the peeled commit.
    assert_eq!(
        find_ref(&refs, "v0.3.0", RefKind::Tag).target.as_str(),
        demo.oid("J")
    );

    // Decoration lookup groups by target.
    let deco = decorations(&refs);
    let head_deco = deco.get(&Oid::new(demo.oid("L")).unwrap()).unwrap();
    assert!(
        head_deco
            .iter()
            .any(|r| r.name == "main" && r.kind == RefKind::LocalBranch)
    );
    assert!(
        head_deco
            .iter()
            .any(|r| r.name == "HEAD" && r.kind == RefKind::Head)
    );
}

#[test]
fn refs_peels_tag_of_tag_to_its_commit() {
    if !require_git() {
        return;
    }
    let demo = demo_repo();
    // v0.3.0 is an annotated tag on commit J; v0.4.0 tags the tag itself.
    git_ok(
        &demo.root,
        &["tag", "-a", "v0.4.0", "-m", "Nested", "v0.3.0"],
    );
    let ctx = discover(&demo.root).unwrap();
    let refs = refs(&ctx).expect("refs");
    assert_eq!(
        find_ref(&refs, "v0.4.0", RefKind::Tag).target.as_str(),
        demo.oid("J"),
        "a tag of a tag must resolve to the commit, not the inner tag object"
    );
}

#[test]
fn refs_lists_remote_branches_and_skips_remote_head() {
    if !require_git() {
        return;
    }
    let demo = demo_repo();
    let target = demo.oid("G");
    git_ok(
        &demo.root,
        &["update-ref", "refs/remotes/origin/main", target],
    );
    git_ok(
        &demo.root,
        &[
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/main",
        ],
    );
    let ctx = discover(&demo.root).unwrap();
    let refs = refs(&ctx).expect("refs");
    let remote = find_ref(&refs, "origin/main", RefKind::RemoteBranch);
    assert_eq!(remote.target.as_str(), target);
    assert!(
        !refs
            .iter()
            .any(|r| r.name == "origin/HEAD" && r.kind == RefKind::RemoteBranch),
        "remote HEAD must be skipped: {refs:?}"
    );
}

#[test]
fn stashes_lists_entries() {
    if !require_git() {
        return;
    }
    let demo = demo_repo();
    std::fs::write(demo.root.join("a.txt"), "stashed change\n").unwrap();
    git_ok(&demo.root, &["stash", "push", "-q", "-m", "wip one"]);
    let ctx = discover(&demo.root).unwrap();
    let stashes = stashes(&ctx).expect("stashes");
    assert_eq!(stashes.len(), 1, "{stashes:?}");
    assert_eq!(stashes[0].name, "stash@{0}");
    assert_eq!(
        stashes[0].sha.as_str(),
        git_ok(&demo.root, &["rev-parse", "stash@{0}"]).trim()
    );
    assert!(
        stashes[0].subject.contains("wip one"),
        "subject: {}",
        stashes[0].subject
    );
    assert!(stashes[0].author_time > 0);
}
