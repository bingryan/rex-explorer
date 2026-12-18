//! Session bookkeeping (Plan Task 0.3, spec §6.1) at the Registry level,
//! backed by the real SQLite store. The stored label is a snapshot —
//! staleness is allowed and expected; these tests only cover the
//! write/read bookkeeping, never liveness.

use rex_explorer_core::Project;
use rex_explorer_core::registry::Registry;
use rex_explorer_storage::Database;
use rex_explorer_storage::store_impl::SqliteStore;
use uuid::Uuid;

struct Fixture {
    _dir: tempfile::TempDir,
    registry: Registry,
    counter: Database,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("test.sqlite");
    let mut db = Database::open(&db_path).unwrap();
    db.migrate().unwrap();
    // Second connection over the same file, used to count raw rows.
    let counter = Database::open(&db_path).unwrap();
    Fixture {
        _dir: dir,
        registry: Registry::new(Box::new(SqliteStore::new(db))),
        counter,
    }
}

fn project(f: &Fixture, name: &str) -> Project {
    let dir = tempfile::tempdir().unwrap();
    f.registry.register(dir.path(), Some(name.into())).unwrap()
}

fn active_rows(f: &Fixture) -> i64 {
    f.counter
        .query_scalar("SELECT COUNT(*) FROM sessions WHERE active = 1")
        .unwrap()
}

fn all_rows(f: &Fixture) -> i64 {
    f.counter
        .query_scalar("SELECT COUNT(*) FROM sessions")
        .unwrap()
}

#[test]
fn record_open_then_resolve_returns_label() {
    let f = fixture();
    let p = project(&f, "sandx");
    assert_eq!(
        f.registry.resolve_active(p.id).unwrap(),
        None,
        "nothing recorded yet"
    );
    f.registry.record_open(p.id, "sandx").unwrap();
    assert_eq!(
        f.registry.resolve_active(p.id).unwrap().as_deref(),
        Some("sandx")
    );
    assert_eq!(active_rows(&f), 1);
}

#[test]
fn record_open_overwrite_keeps_exactly_one_active_row() {
    let f = fixture();
    let p = project(&f, "twice");
    f.registry.record_open(p.id, "first").unwrap();
    f.registry.record_open(p.id, "second").unwrap();
    assert_eq!(
        f.registry.resolve_active(p.id).unwrap().as_deref(),
        Some("second")
    );
    assert_eq!(active_rows(&f), 1, "exactly one active row per project");
    assert_eq!(
        all_rows(&f),
        2,
        "superseded rows are kept as inactive history"
    );
}

#[test]
fn mark_inactive_then_resolve_returns_none() {
    let f = fixture();
    let p = project(&f, "closing");
    f.registry.record_open(p.id, "closing").unwrap();
    f.registry.mark_inactive(p.id).unwrap();
    assert_eq!(f.registry.resolve_active(p.id).unwrap(), None);
    assert_eq!(active_rows(&f), 0);
    // Idempotent.
    f.registry.mark_inactive(p.id).unwrap();
}

#[test]
fn remove_project_removes_session_rows() {
    let f = fixture();
    let p = project(&f, "doomed");
    f.registry.record_open(p.id, "doomed").unwrap();
    assert!(all_rows(&f) >= 1);
    f.registry.remove(p.id).unwrap();
    assert_eq!(all_rows(&f), 0, "project removal must cascade session rows");
    assert_eq!(f.registry.resolve_active(p.id).unwrap(), None);
}

#[test]
fn resolve_active_unknown_project_returns_none() {
    let f = fixture();
    assert_eq!(f.registry.resolve_active(Uuid::new_v4()).unwrap(), None);
}

#[test]
fn record_open_unknown_project_is_not_found() {
    let f = fixture();
    assert!(matches!(
        f.registry.record_open(Uuid::new_v4(), "ghost"),
        Err(rex_explorer_core::Error::NotFound(_))
    ));
    assert_eq!(all_rows(&f), 0, "no orphan session row may be written");
}

#[test]
fn session_repo_mark_inactive_and_resolve_active() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = Database::open(&dir.path().join("test.sqlite")).unwrap();
    db.migrate().unwrap();
    let project = Project::new(
        tempfile::tempdir().unwrap().path().to_path_buf(),
        Some("repo-level".into()),
    )
    .unwrap();
    db.project_repo().insert(&project).unwrap();

    let sessions = db.session_repo();
    let a = rex_explorer_core::Session::new(project.id, "rex: a", "rex", Some("label-a".into()));
    db.session_repo()
        .replace_active_for_project(project.id, &a)
        .unwrap();

    let resolved = sessions.resolve_active_for_project(project.id).unwrap();
    assert_eq!(resolved.unwrap().external_id.as_deref(), Some("label-a"));

    sessions.mark_inactive_for_project(project.id).unwrap();
    assert!(
        sessions
            .resolve_active_for_project(project.id)
            .unwrap()
            .is_none()
    );
    // History row survives, inactive.
    let listed = sessions.list_for_project(project.id).unwrap();
    assert_eq!(listed.len(), 1);
    assert!(!listed[0].active);
}
