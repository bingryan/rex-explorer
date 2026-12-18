use rex_explorer_core::{Project, Repository, Session};
use rex_explorer_storage::Database;

fn temp_db() -> (tempfile::TempDir, Database) {
    let dir = tempfile::tempdir().unwrap();
    let mut db = Database::open(&dir.path().join("test.sqlite")).unwrap();
    db.migrate().unwrap();
    (dir, db)
}

#[test]
fn repository_add_list_and_remove_roundtrip() {
    let project_dir = tempfile::tempdir().unwrap();
    let repo_dir = tempfile::tempdir().unwrap();
    let (_dbdir, db) = temp_db();
    let project = Project::new(project_dir.path().to_path_buf(), Some("p".into())).unwrap();
    db.project_repo().insert(&project).unwrap();
    let repo = Repository::new(
        repo_dir.path().to_path_buf(),
        Some("https://example.com/r.git".into()),
        Some("main".into()),
    )
    .unwrap();
    let stored = db
        .repository_repo()
        .add_to_project(project.id, &repo)
        .unwrap();
    assert_eq!(stored.id, repo.id);
    let listed = db.repository_repo().list_for_project(project.id).unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, repo.id);
    assert_eq!(
        listed[0].remote_url.as_deref(),
        Some("https://example.com/r.git")
    );
    assert_eq!(listed[0].default_branch.as_deref(), Some("main"));
    db.repository_repo()
        .remove_from_project(project.id, repo.id)
        .unwrap();
    assert!(
        db.repository_repo()
            .list_for_project(project.id)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn repository_add_reuses_same_root_path_without_duplicate_row() {
    let project_dir = tempfile::tempdir().unwrap();
    let project_dir2 = tempfile::tempdir().unwrap();
    let repo_dir = tempfile::tempdir().unwrap();
    let (_dbdir, db) = temp_db();
    let p1 = Project::new(project_dir.path().to_path_buf(), Some("p1".into())).unwrap();
    let p2 = Project::new(project_dir2.path().to_path_buf(), Some("p2".into())).unwrap();
    db.project_repo().insert(&p1).unwrap();
    db.project_repo().insert(&p2).unwrap();
    let r1 = Repository::new(
        repo_dir.path().to_path_buf(),
        Some("https://example.com/r.git".into()),
        Some("main".into()),
    )
    .unwrap();
    let r2 = Repository::new(repo_dir.path().to_path_buf(), None, None).unwrap();
    let stored1 = db.repository_repo().add_to_project(p1.id, &r1).unwrap();
    let stored2 = db.repository_repo().add_to_project(p2.id, &r2).unwrap();
    assert_eq!(stored1.id, stored2.id);
    assert_eq!(
        db.query_scalar("SELECT COUNT(*) FROM repositories")
            .unwrap(),
        1
    );
    let l1 = db.repository_repo().list_for_project(p1.id).unwrap();
    let l2 = db.repository_repo().list_for_project(p2.id).unwrap();
    assert_eq!(l1[0].id, l2[0].id);
    // Re-adding with no metadata must not erase the first project's values.
    assert_eq!(
        l1[0].remote_url.as_deref(),
        Some("https://example.com/r.git")
    );
    assert_eq!(l1[0].default_branch.as_deref(), Some("main"));
    assert_eq!(
        l2[0].remote_url.as_deref(),
        Some("https://example.com/r.git")
    );
}

#[test]
fn session_replace_active_marks_previous_inactive() {
    let project_dir = tempfile::tempdir().unwrap();
    let (_dbdir, db) = temp_db();
    let project = Project::new(project_dir.path().to_path_buf(), Some("p".into())).unwrap();
    db.project_repo().insert(&project).unwrap();
    let a = Session::new(project.id, "rex: a", "rex", Some("w1".into()));
    db.session_repo()
        .replace_active_for_project(project.id, &a)
        .unwrap();
    let b = Session::new(project.id, "rex: b", "rex", Some("w2".into()));
    db.session_repo()
        .replace_active_for_project(project.id, &b)
        .unwrap();
    let listed = db.session_repo().list_for_project(project.id).unwrap();
    assert_eq!(listed.len(), 2);
    // Newest first so the active session is always the one shown first.
    assert!(listed[0].active);
    assert!(!listed[1].active);
}

#[test]
fn remove_project_cascades_repositories_and_sessions() {
    let project_dir = tempfile::tempdir().unwrap();
    let repo_dir = tempfile::tempdir().unwrap();
    let (_dbdir, db) = temp_db();
    let project = Project::new(project_dir.path().to_path_buf(), Some("p".into())).unwrap();
    db.project_repo().insert(&project).unwrap();
    let repo = Repository::new(repo_dir.path().to_path_buf(), None, None).unwrap();
    db.repository_repo()
        .add_to_project(project.id, &repo)
        .unwrap();
    let session = Session::new(project.id, "rex: p", "rex", None);
    db.session_repo().insert(&session).unwrap();
    db.project_repo().remove(project.id).unwrap();
    assert_eq!(
        db.query_scalar("SELECT COUNT(*) FROM project_repositories")
            .unwrap(),
        0
    );
    assert_eq!(db.query_scalar("SELECT COUNT(*) FROM sessions").unwrap(), 0);
}
